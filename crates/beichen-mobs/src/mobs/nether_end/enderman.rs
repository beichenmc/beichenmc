//! Enderman — `enderman` (`Enderman`; the
//! class is `EnderMan` before 26.3).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (`Enderman.registerGoals`), the post-tick pass
//! (water damage, the bright-day teleport, the stare bookkeeping), the
//! carried-block write helpers (`EndermanTakeBlockGoal` /
//! `EndermanLeaveBlockGoal` server halves) and the hurt reaction
//! (`Enderman.hurtServer`'s teleport).
//!
//! Documented omissions:
//! - The `AngryAt` UUID is not resolved to an entity on load (`mob_from_nbt`
//!   has no world); the persistent-anger timer restores, the target does not.
//! - The `#hurts_water_sensitive_entities` tag read of a thrown potion
//!   (`hurtWithCleanWater`, `Enderman`) is done by the caller and
//!   passed to `on_potion_hurt`, which applies the rest of that branch.
//! - `speak`/stare sounds (client-side `playLocalSound`).

use mc_ai::goals::{
    EndermanFreezeWhenLookedAt, FloatGoal, HurtByTargetGoal, LookAtPlayerGoal, MeleeAttackGoal,
    NearestAttackableTargetGoal, RandomLookAroundGoal, TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_data::math::{BlockPos, Vec3};
use mc_physics::{clip_blocks, FluidMode, ShapeMode};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::{EntData, PhysicsWorld};
use beichen_gameplay_world::WorldOps as _;

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `Enderman.registerGoals` (`Enderman`).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(1, Box::new(EndermanFreezeWhenLookedAt::new()));
    goals.add_goal(2, Box::new(MeleeAttackGoal::new(1.0, false)));
    // `new WaterAvoidingRandomStrollGoal(this, 1.0, 0.0F)` — probability 0.
    goals.add_goal(7, Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.0)));
    goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
    goals.add_goal(10, Box::new(EndermanLeaveBlockGoal::new()));
    goals.add_goal(11, Box::new(EndermanTakeBlockGoal::new()));
    // `EndermanLookForPlayerGoal` (`Enderman`): the anger gate is
    // `isBeingStaredBy(target) || isAngryAt(target)`, evaluated per candidate
    // through `MobWorld::is_being_stared_by` plus the persistent-anger state.
    targets.add_goal(
        1,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, false, false)
                .with_stare_or_angry(),
        ),
    );
    targets.add_goal(2, Box::new(HurtByTargetGoal::new(Vec::new())));
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::with_interval(
            TargetKind::TypeId(type_id("minecraft:endermite")),
            10,
            true,
            false,
        )),
    );
}

/// `Enderman.EndermanTakeBlockGoal` (`Enderman`): every tick a
/// 1-in-`reducedTickDelay(20)` roll picks a `(x-2..x+2, y..y+3, z-2..z+2)`
/// block, requires the OUTLINE clip from the enderman's block centre to the
/// block centre and an `#enderman_holdable` state, then removes it.
pub struct EndermanTakeBlockGoal {
    _private: (),
}

impl EndermanTakeBlockGoal {
    pub fn new() -> Self {
        Self { _private: () }
    }
}

impl mc_ai::Goal for EndermanTakeBlockGoal {
    fn can_use(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) -> bool {
        if ctx.mob.has_carried_block {
            return false;
        }
        if !ctx.world.mob_griefing() {
            return false;
        }
        ctx.random.next_int(mc_ai::goal::reduced_tick_delay(20)) == 0
    }

    fn tick(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) {
        let base = ctx.mob.block_position();
        let xt = mc_ai::mth::floor_f64(ctx.mob.pos.x - 2.0 + ctx.random.next_double() * 4.0);
        let yt = mc_ai::mth::floor_f64(ctx.mob.pos.y + ctx.random.next_double() * 3.0);
        let zt = mc_ai::mth::floor_f64(ctx.mob.pos.z - 2.0 + ctx.random.next_double() * 4.0);
        let pos = BlockPos::new(xt, yt, zt);
        let state = ctx.world.block_state(pos);
        if !state.is_in_tag("minecraft:enderman_holdable") {
            return;
        }
        let from = Vec3::new(base.x as f64 + 0.5, yt as f64 + 0.5, base.z as f64 + 0.5);
        let to = Vec3::new(xt as f64 + 0.5, yt as f64 + 0.5, zt as f64 + 0.5);
        if !ctx.world.can_reach_block_outline(from, to, pos) {
            return;
        }
        ctx.actions.push(mc_ai::AiAction::EndermanPickUp(pos));
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }
}

/// `Enderman.EndermanLeaveBlockGoal` (`Enderman`).
pub struct EndermanLeaveBlockGoal {
    _private: (),
}

impl EndermanLeaveBlockGoal {
    pub fn new() -> Self {
        Self { _private: () }
    }
}

impl mc_ai::Goal for EndermanLeaveBlockGoal {
    fn can_use(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) -> bool {
        ctx.mob.has_carried_block
            && ctx.world.mob_griefing()
            && ctx.random.next_int(mc_ai::goal::reduced_tick_delay(2000)) == 0
    }

    fn tick(&mut self, ctx: &mut mc_ai::GoalCtx<'_>) {
        let xt = mc_ai::mth::floor_f64(ctx.mob.pos.x - 1.0 + ctx.random.next_double() * 2.0);
        let yt = mc_ai::mth::floor_f64(ctx.mob.pos.y + ctx.random.next_double() * 2.0);
        let zt = mc_ai::mth::floor_f64(ctx.mob.pos.z - 1.0 + ctx.random.next_double() * 2.0);
        // The placement gates (`canPlaceBlock`) are re-checked server-side in
        // `place_block` so the write and the check cannot drift.
        ctx.actions
            .push(mc_ai::AiAction::EndermanPlace(BlockPos::new(xt, yt, zt)));
    }
}

/// `Enderman.EndermanTakeBlockGoal.tick`'s write (`Enderman`):
/// `level.removeBlock(pos, false)` then `setCarriedBlock(state.getBlock().
/// defaultBlockState())`.
pub fn pick_up_block(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    let level = server.entity_level(eid);
    let state = server.get_block(level, pos);
    if !state.is_in_tag("minecraft:enderman_holdable") {
        return;
    }
    server.set_block(level, pos, mc_data::block::BlockState::AIR, 3);
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        let carriable = state.block().default_state();
        if let MobVariant::Enderman { carried, .. } = &mut mob.variant {
            *carried = Some(carriable);
        }
        mob.ai.state.has_carried_block = true;
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::OptionalBlockState(Some(carriable)),
        ));
    }
}

/// `Level.getEntities(enderman, AABB.unitCubeFromLowerCorner(pos)).isEmpty()` (`Enderman`): no living entity of
/// the enderman's level other than the enderman overlaps the cell. `AABB.intersects` is strict. Players count while
/// alive (spectators too); a dying mob is not alive. The store keeps the box centre, so a store entity's feet are
/// `pos.y - h / 2` (`mobs::check_despawn`).
fn cell_has_no_living_entity(server: &mut beichen_state::ServerState, eid: i32, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    let cell = mc_data::math::Aabb::new(
        pos.x as f64,
        pos.y as f64,
        pos.z as f64,
        pos.x as f64 + 1.0,
        pos.y as f64 + 1.0,
        pos.z as f64 + 1.0,
    );
    let meets = |b: &mc_data::math::Aabb| {
        b.min_x < cell.max_x
            && b.max_x > cell.min_x
            && b.min_y < cell.max_y
            && b.max_y > cell.min_y
            && b.min_z < cell.max_z
            && b.max_z > cell.min_z
    };
    if server
        .players().players
        .values()
        .any(|p| p.level == level && !p.dead && meets(&beichen_player::movement::player_box(p.pose, p.pos)))
    {
        return false;
    }
    let mut nearby = Vec::new();
    server.level_mut(level).entities.nearby_entity_eids(cell, &mut nearby);
    let store = &server.level(level).entities;
    nearby.into_iter().all(|other_eid| {
        if other_eid == eid {
            return true;
        }
        let Some(e) = store.get(other_eid) else {
            return true;
        };
        if e.removed {
            return true;
        }
        let (w, h) = match &e.data {
            EntData::Mob(m) => {
                if m.living.is_dead_or_dying() {
                    return true;
                }
                m.dims()
            }
            _ => e.kind.dims(),
        };
        let (w, h) = (w as f64, h as f64);
        let hw = w / 2.0;
        let feet_y = e.pos.y - h / 2.0;
        let overlaps = e.pos.x - hw < cell.max_x
            && e.pos.x + hw > cell.min_x
            && feet_y < cell.max_y
            && feet_y + h > cell.min_y
            && e.pos.z - hw < cell.max_z
            && e.pos.z + hw > cell.min_z;
        !overlaps
    })
}

/// `Enderman.EndermanLeaveBlockGoal.tick`'s write (`Enderman`) —
/// the `canPlaceBlock` gates plus `level.setBlock(pos, carried, 3)`.
pub fn place_block(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    let level = server.entity_level(eid);
    let carried = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match &mob.variant {
            MobVariant::Enderman { carried, .. } => *carried,
            _ => None,
        }
    };
    let Some(carried) = carried else { return };
    // `carried = Block.updateFromNeighbourShapes(carried, level, pos)` (`Enderman`): the carried state settles
    // against its neighbours at the cell, and the settled state is what the gates test and what gets placed.
    let carried = beichen_gameplay_world::items::update_from_neighbour_shapes(server, level, pos, carried);
    let target = server.get_block(level, pos);
    let below = server.get_block(level, BlockPos::new(pos.x, pos.y - 1, pos.z));
    // `canPlaceBlock` (`Enderman`): air target, non-air non-bedrock below with a full collision
    // block, the carried state survives at the cell, and no living entity overlaps the cell.
    let can_place = target.is_air()
        && !below.is_air()
        && below.block().name() != "minecraft:bedrock"
        && below.physics().is_collision_shape_full_block
        && beichen_world::blocks::can_survive_state(&mut server.level_ctx(level), carried, pos)
        && cell_has_no_living_entity(server, eid, level, pos)
        && server.entity_of(eid).is_some();
    if !can_place {
        return;
    }
    server.set_block(level, pos, carried, 3);
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        if let MobVariant::Enderman { carried, .. } = &mut mob.variant {
            *carried = None;
        }
        mob.ai.state.has_carried_block = false;
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::OptionalBlockState(None),
        ));
    }
}

/// `Enderman.aiStep`/`customServerAiStep`/`isBeingStaredBy` server half, run
/// after `travel`:
///
/// * the bright-day teleport (`Enderman`);
/// * the stare flag (`DATA_CREEPY` follows the target; `DATA_STARED_AT` is set by
///   the stare goal's start and cleared by `setTarget(null)`, `Enderman`).
///
/// The enderman's `isSensitiveToWater` (`Enderman`) drown damage runs
/// from the shared `LivingEntity.aiStep` tail (`LivingEntity`,
/// `mobs::water_sensitivity`), not from here: `aiStep` has exactly one such
/// site and a second one would double the damage per tick.
/// `NeutralMob.readPersistentAngerSaveData`'s `angry_at` resolution (`NeutralMob`): a saved
/// anger target that is online again becomes the target id, and the UUID is kept while the target is
/// known (`EntityReference.of`).
pub fn resolve_angry_at(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((target, saved)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match &mob.variant {
            MobVariant::Enderman { anger_target, angry_at, .. } => Some((*anger_target, *angry_at)),
            _ => None,
        },
        _ => None,
    }) else {
        return;
    };
    let resolved = match (target, saved) {
        (None, Some(u)) => server.find_entity_by_uuid(u),
        _ => None,
    };
    let known = target.or(resolved);
    let uuid = known.and_then(|t| {
        server.players().players.get(&t).map(|p| p.identity.uuid).or_else(|| server.entity_of(t).map(|e| e.uuid))
    });
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Enderman { anger_target, angry_at, .. } = &mut mob.variant {
            if resolved.is_some() {
                *anger_target = resolved;
            }
            if uuid.is_some() {
                *angry_at = uuid;
            }
        }
    }
}

pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    resolve_angry_at(server, eid);
    // --- bright-day teleport (`customServerAiStep`) -----------------------
    let pos = {
        let Some(e) = server.entity_of(eid) else { return };
        // `blockPosition()` is the feet block, not the body centre.
        e.feet_pos()
    };
    let (bright, seconds_since_target_change, can_see_sky, light) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        (
            // `Level.isBrightOutside` (`Level`) is false in a fixed-time dimension (the End, the Nether).
            mob.ai.state.is_bright_outside && !server.level(e.level).spec.has_fixed_time,
            e.tick_count() - mob.ai.state.target_change_tick,
            crate::mobs::world_can_see_sky(
                &server.level(e.level).world,
                BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32),
            ),
            mob.ai.state.light_level_magic,
        )
    };
    if bright && seconds_since_target_change >= 600 && can_see_sky && light > 0.5 {
        // `Enderman.customServerAiStep`'s day-teleport roll — `this.random`
        // (`Enderman`), the enderman's own `Entity.random`
        // stream.
        let roll = server
            .entity_random(eid)
            .map(|rng| rng.next_f32())
            .unwrap_or(1.0);
        if roll * 30.0 < (light - 0.4) * 2.0 {
            // `Enderman.customServerAiStep` clears the target before the
            // day-teleport (`Enderman`): `setTarget(null)`.
            crate::mobs::set_mob_target(server, eid, None);
            crate::mobs::teleport_entity(server, eid);
            if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
                return;
            }
        }
    }

    // `DATA_CREEPY` is written by `setTarget` from its raw argument (`set_mob_target`, `Enderman`), not from
    // the validated target here. `DATA_STARED_AT` is set by the stare goal's start and cleared by `setTarget(null)`.
    // `EndermanLookForPlayerGoal.tick`'s pending arm (`Enderman`) only sets the target and returns: no
    // stare teleport and no `teleportTime` count runs on that tick. `ctx.set_target` stamped `target_acquired_tick`
    // with this tick, so the stare arm starts on the next tick.
    let target_set_this_tick = server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.ai.state.target_acquired_tick == e.tick_count()));
    // `EndermanLookForPlayerGoal` is a target goal without `requiresUpdateEveryTick`, so
    // `Mob.serverAiStep` only ticks it on the even `(tickCount + id)` steps (the odd ones
    // run `tickRunningGoals(false)`). Ticking it every tick doubled both the stare
    // teleports and the `teleportTime` count toward `teleportTowards`.
    let goal_ticks_now = server.entity_of(eid).is_some_and(|e| look_goal_ticks(e.tick_count(), eid));
    if !target_set_this_tick && goal_ticks_now {
        look_for_player_tick(server, eid);
    }
}

/// `Mob.serverAiStep`'s selector cadence for a goal that does not update every tick:
/// `(tickCount + id) % 2 != 0 && tickCount > 1` skips it.
fn look_goal_ticks(tick_count: i32, eid: i32) -> bool {
    !(tick_count.wrapping_add(eid) % 2 != 0 && tick_count > 1)
}

/// The random draws the teleports take from the enderman's own stream, in vanilla's order: `nextDouble` and
/// `nextInt(bound)`. Implemented for the server's entity stream and the parity probe's `RandomSource`.
pub trait TeleportDraws {
    fn draw_double(&mut self) -> f64;
    fn draw_int(&mut self, bound: i32) -> i32;
}

impl TeleportDraws for mc_random::GameRng {
    fn draw_double(&mut self) -> f64 {
        self.next_f64()
    }
    fn draw_int(&mut self, bound: i32) -> i32 {
        self.next_int(bound)
    }
}

/// `Enderman.teleport()` (`Enderman`): x and z are 32 blocks either side of the enderman (`nextDouble()`),
/// y is `getY() + (nextInt(64) - 32)`. Draws in that order.
pub fn random_teleport_destination(feet: Vec3, random: &mut impl TeleportDraws) -> Vec3 {
    let x = feet.x + (random.draw_double() - 0.5) * 64.0;
    let y = feet.y + (random.draw_int(64) - 32) as f64;
    let z = feet.z + (random.draw_double() - 0.5) * 64.0;
    Vec3::new(x, y, z)
}

/// `Enderman.teleportTowards(entity)` (`Enderman`): the direction from the target's eyes to the enderman's
/// middle, normalized as `Vec3.normalize` does (zero below 9.999999747378752E-6). The destination lies 16 blocks from
/// the enderman along the opposite way, scattered by `(nextDouble() - 0.5) * 8` in x and z and `nextInt(16) - 8` in y.
pub fn teleport_towards_destination(
    feet: Vec3,
    height: f64,
    target_feet: Vec3,
    target_eye_y: f64,
    random: &mut impl TeleportDraws,
) -> Vec3 {
    let (dx, dy, dz) = (feet.x - target_feet.x, feet.y + height * 0.5 - target_eye_y, feet.z - target_feet.z);
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    let dir = if len < 9.999_999_747_378_752e-6 { Vec3::ZERO } else { Vec3::new(dx / len, dy / len, dz / len) };
    let x = feet.x + (random.draw_double() - 0.5) * 8.0 - dir.x * 16.0;
    let y = feet.y + (random.draw_int(16) - 8) as f64 - dir.y * 16.0;
    let z = feet.z + (random.draw_double() - 0.5) * 8.0 - dir.z * 16.0;
    Vec3::new(x, y, z)
}

/// `EndermanLookForPlayerGoal.tick` (`Enderman`) against the enderman's target, a player. A stare from
/// inside 16 squared blocks teleports randomly and resets `teleportTime`. Otherwise, beyond 256 squared blocks, the goal
/// counts `teleportTime` up and calls `teleportTowards` once it reaches `adjustedTickDelay(30)`, which is 15 for a goal
/// that does not update every tick (`Goal`); a successful teleport resets the count.
fn look_for_player_tick(server: &mut beichen_state::ServerState, eid: i32) {
    // `EndermanLookForPlayerGoal.tick` (`Enderman`) reads the goal's target, which the goal drops
    // while `Mob.getTarget()` is null: the validated target here is that read.
    let Some(target) = crate::mobs::valid_target_id(server, eid) else { return };
    // `this.target != null && !this.enderman.isPassenger()`.
    if beichen_gameplay_world::passengers::vehicle_of(server, eid).is_some() {
        return;
    }
    let Some((player, player_eye)) = server.players().players.get(&target).map(|p| (p.pos, crate::mobs::player_entity_ref(p).eye_y)) else {
        return;
    };
    let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) else { return };
    let dist = {
        let (dx, dy, dz) = (player.x - feet.x, player.y - feet.y, player.z - feet.z);
        dx * dx + dy * dy + dz * dz
    };
    // `isBeingStaredBy(target)` is per target (`Enderman`).
    let stared = is_being_stared_by(server, eid, target);
    let mut teleport_now = false;
    let mut towards = false;
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Enderman { teleport_time, .. } = &mut m.variant {
                if stared {
                    teleport_now = dist < 16.0;
                    *teleport_time = 0;
                } else if dist > 256.0 {
                    towards = *teleport_time >= 15;
                    *teleport_time += 1;
                }
            }
        }
    }
    if teleport_now {
        crate::mobs::teleport_entity(server, eid);
    }
    if towards && teleport_towards(server, eid, player, player_eye) {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(m) = &mut e.data {
                if let MobVariant::Enderman { teleport_time, .. } = &mut m.variant {
                    *teleport_time = 0;
                }
            }
        }
    }
}

/// `Enderman.teleportTowards(entity)` (`Enderman`) on the target player. `player_eye` is the player's
/// `getEyeY()`, which follows the pose (`player_entity_ref`).
fn teleport_towards(server: &mut beichen_state::ServerState, eid: i32, player: Vec3, player_eye: f64) -> bool {
    let Some((feet, height)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some((e.feet_pos(), m.dims().1 as f64)),
        _ => None,
    }) else {
        return false;
    };
    let Some(dest) = server
        .entity_random(eid)
        .map(|rng| teleport_towards_destination(feet, height, player, player_eye, rng))
    else {
        return false;
    };
    crate::mobs::teleport_entity_to(server, eid, dest.x, dest.y, dest.z)
}

/// The enderman's stare origin: its feet, `getEyeY()` (feet + `Mob.eye_height`), the follow range
/// (`getFollowDistance`) and its type id for the visibility lookup.
fn stare_origin(server: &beichen_state::ServerState, eid: i32) -> Option<(Vec3, f64, f64, u16)> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let feet = e.feet_pos();
    Some((
        feet,
        feet.y + mob.eye_height() as f64,
        mob.living.attributes.value_now("follow_range"),
        type_id("minecraft:enderman"),
    ))
}

/// `PLAYER_NOT_WEARING_DISGUISE_ITEM` (`LivingEntity`): a head item in
/// `#gaze_disguise_equipment` (the carved pumpkin) hides the player.
fn wears_gaze_disguise(p: &beichen_player::Player) -> bool {
    let head = p.inventory.slots.get(5).and_then(|s| s.0.as_ref()).map(|s| s.item);
    head.is_some_and(is_gaze_disguise)
}

/// `#gaze_disguise_equipment` membership, with the carved pumpkin as the floor when
/// the tag is absent from the loaded data.
fn is_gaze_disguise(item: mc_data::item::Item) -> bool {
    mc_data::item::Item::from_name("minecraft:carved_pumpkin") == Some(item)
        || (item.0 != 0 && mc_data::tags::item_contains("minecraft:gaze_disguise_equipment", item.0))
}

/// `Vec3.normalize` (`Vec3`): zero below 9.999999747378752E-6, else each component over the length.
fn normalized((x, y, z): (f64, f64, f64)) -> (f64, f64, f64) {
    let d = (x * x + y * y + z * z).sqrt();
    if d < 9.999_999_747_378_752e-6 {
        (0.0, 0.0, 0.0)
    } else {
        (x / d, y / d, z / d)
    }
}

/// `LivingEntity.isLookingAtMe(player, 0.025, true, false, gazeY)` (`LivingEntity`): the player's
/// normalized view against the direction to the enderman's gaze point, in a cone that narrows with distance, and with
/// line of sight from the player's eye.
fn is_looking_at_me<G: mc_physics::BlockGetter>(world: &G, enderman: Vec3, gaze_y: f64, p: &beichen_player::Player) -> bool {
    let snap = crate::mobs::player_entity_ref(p);
    let (dx, dy, dz) = (enderman.x - snap.pos.x, gaze_y - snap.eye_y, enderman.z - snap.pos.z);
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    let dir = normalized((dx, dy, dz));
    let look = normalized(view_vector(p.x_rot, p.y_rot));
    let dot = look.0 * dir.0 + look.1 * dir.1 + look.2 * dir.2;
    if !(dot > 1.0 - 0.025 / dist) {
        return false;
    }
    sees(world, Vec3::new(snap.pos.x, snap.eye_y, snap.pos.z), Vec3::new(enderman.x, gaze_y, enderman.z))
}

/// `Enderman.isBeingStaredBy` (`Enderman`): the disguise check, then `isLookingAtMe`.
pub fn stares<G: mc_physics::BlockGetter>(world: &G, enderman: Vec3, gaze_y: f64, p: &beichen_player::Player) -> bool {
    !wears_gaze_disguise(p) && is_looking_at_me(world, enderman, gaze_y, p)
}

/// `Enderman.isBeingStaredBy(player)` for one player.
fn is_being_stared_by(server: &beichen_state::ServerState, eid: i32, player: i32) -> bool {
    let Some((feet, gaze_y, _, _)) = stare_origin(server, eid) else { return false };
    let world = PhysicsWorld { world: &server.level(server.entity_level(eid)).world };
    server.players().players.get(&player).is_some_and(|p| stares(&world, feet, gaze_y, p))
}

/// Probe hook (`parity-probe mob_combat`, the `stare` op): `(DATA_CREEPY, DATA_STARED_AT, target id)` of the enderman, the
/// target as `Mob.getTarget()` reads it.
pub fn probe_flags(server: &beichen_state::ServerState, eid: i32) -> Option<(bool, bool, Option<i32>)> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let MobVariant::Enderman { creepy, stared_at, .. } = &mob.variant else { return None };
    Some((*creepy, *stared_at, crate::mobs::valid_target_id(server, eid)))
}

/// Probe hook: `Enderman.isBeingStaredBy(player)` for one player (`Enderman`).
pub fn is_being_stared_by_probe(server: &beichen_state::ServerState, eid: i32, player: i32) -> bool {
    is_being_stared_by(server, eid, player)
}

/// `LivingEntity.hasLineOfSight` (`LivingEntity`): the segment is at most 128 blocks long and clear of
/// collision shapes (`ClipContext.Block.COLLIDER`, `Fluid.NONE`).
fn sees<G: mc_physics::BlockGetter>(world: &G, from: Vec3, to: Vec3) -> bool {
    let (dx, dy, dz) = (to.x - from.x, to.y - from.y, to.z - from.z);
    if (dx * dx + dy * dy + dz * dz).sqrt() > 128.0 {
        return false;
    }
    clip_blocks(from, to, world, ShapeMode::Collider, FluidMode::None).is_none()
}

/// `Entity.getViewVector(1.0F)` = `calculateViewVector` (`Entity`).
fn view_vector(x_rot: f32, y_rot: f32) -> (f64, f64, f64) {
    let v = mc_rules::projectile::calculate_view_vector(x_rot, y_rot);
    (v.x, v.y, v.z)
}

/// `Enderman.setBeingStaredAt` (`Enderman`), from `EndermanLookForPlayerGoal.start`: the
/// enderman's `DATA_STARED_AT` goes true and syncs (the client plays the stare sound on `DATA_CREEPY` while it is set).
pub fn set_being_stared_at(server: &mut beichen_state::ServerState, eid: i32) {
    let changed = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        match &mut mob.variant {
            MobVariant::Enderman { stared_at, .. } if !*stared_at => {
                *stared_at = true;
                true
            }
            _ => false,
        }
    };
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(18, mc_protocol::metadata::EntityDataValue::Boolean(true)));
        }
    }
}

/// The `DATA_STARED_AT` reset of `Enderman.setTarget(null)` (`Enderman`): true when the flag was set, so the
/// caller syncs it.
pub fn clear_stared_at(mob: &mut MobData) -> bool {
    match &mut mob.variant {
        MobVariant::Enderman { stared_at, .. } if *stared_at => {
            *stared_at = false;
            true
        }
        _ => false,
    }
}

/// `Enderman.setTarget` (`Enderman`), reached through the central `set_mob_target`. A target stamps
/// `targetChangeTime` with the current tick, sets `DATA_CREEPY` and adds the transient `minecraft:attacking` speed
/// modifier (+0.15, `ADD_VALUE`); clearing it resets the stamp to 0, clears `DATA_CREEPY` and removes the modifier.
/// `raw` is the target as passed in, before `asValidTarget` (`Mob.setTarget`, `Mob`), which is what the
/// vanilla override branches on: a target that the mob cannot attack still sets `DATA_CREEPY`.
///
/// Returns whether `DATA_CREEPY` changed, so the caller syncs it.
pub fn on_set_target(mob: &mut MobData, raw: Option<i32>, now: i32) -> bool {
    mob.ai.state.target_change_tick = if raw.is_some() { now } else { 0 };
    let creepy_changed = match &mut mob.variant {
        MobVariant::Enderman { creepy, .. } if *creepy != raw.is_some() => {
            *creepy = raw.is_some();
            true
        }
        _ => false,
    };
    let speed = mob.living.attributes.ensure(&mc_rules::attributes::MOVEMENT_SPEED);
    if raw.is_some() {
        if !speed.has_modifier(SPEED_MODIFIER_ATTACKING_ID) {
            speed.add_transient_modifier(mc_rules::attributes::AttributeModifier {
                id: SPEED_MODIFIER_ATTACKING_ID.into(),
                amount: SPEED_MODIFIER_ATTACKING,
                operation: mc_rules::attributes::ModifierOp::AddValue,
            });
        }
    } else {
        speed.remove_modifier(SPEED_MODIFIER_ATTACKING_ID);
    }
    creepy_changed
}

/// `Enderman.SPEED_MODIFIER_ATTACKING` (`Enderman`): `minecraft:attacking`, +0.15.
const SPEED_MODIFIER_ATTACKING_ID: &str = "minecraft:attacking";
const SPEED_MODIFIER_ATTACKING: f64 = 0.15000000596046448;

/// `Enderman.hurtServer` (`Enderman`,
/// 26.3). The 26.3 override reordered the branches:
///
/// * a `#is_projectile` hit **cancels the damage** and retries up to 64
///   random teleports (`repeatedlyTryToTeleport`), and none of it
///   happens while the enderman is a passenger (the check moved into
///   `teleport(x, y, z)`);
/// * a thrown potion takes the `hurtWithCleanWater` branch and then also
///   retries the teleports;
/// * anything else is `super.hurtServer`, and the 90% retaliate-teleport
///   (`random.nextInt(10) != 0`) applies only when the causing entity is not
///   a `LivingEntity`.
pub fn on_hurt(server: &mut beichen_state::ServerState, eid: i32, is_projectile: bool, has_living_source: bool) {
    if is_projectile {
        crate::mobs::repeatedly_try_to_teleport(server, eid);
        return;
    }
    if !has_living_source {
        // `this.random.nextInt(10) != 0` (`Enderman`) — the
        // enderman's own `Entity.random` stream, drawn only for the
        // non-projectile, sourceless case, matching vanilla's short-circuit
        // order.
        let roll = server
            .entity_random(eid)
            .map(|rng| rng.next_int(10))
            .unwrap_or(0);
        if roll != 0 {
            crate::mobs::teleport_entity(server, eid);
        }
    }
}

/// `Enderman.hurtServer`'s thrown-potion arm (`Enderman`,
/// `hurtWithCleanWater`): only a potion in
/// `#hurts_water_sensitive_entities` lands damage, and the teleport retries run
/// whatever the potion was.
pub fn on_potion_hurt(server: &mut beichen_state::ServerState, eid: i32, hurts_water_sensitive: bool) -> bool {
    crate::mobs::repeatedly_try_to_teleport(server, eid);
    hurts_water_sensitive
}

/// `Enderman.projectileReceivesSideEffectsOnHit` (`Enderman`,
/// 26.3): the arrow/trident posts its hit sound and deflects only when the
/// enderman really took the hit.
pub fn projectile_receives_side_effects(was_hurt: bool) -> bool {
    was_hurt
}

/// `Creeper`-style star sound is client-side; the teleport sound is played by
/// `teleport_entity`.
/// `Enderman.requiresCustomPersistence` (`Enderman`).
pub fn requires_custom_persistence(mob: &MobData) -> bool {
    match &mob.variant {
        MobVariant::Enderman { carried, .. } => carried.is_some(),
        _ => false,
    }
}

/// `Enderman.dropCustomDeathLoot` (`Enderman`): the carried block drops its `getDrops` with a fake
/// diamond axe enchanted by `minecraft:enderman_loot_drop` (silk touch 1). The enchant rolls the enderman's own
/// random stream (`this.getRandom()`), the loot the level stream of the block's table. Called inside the
/// `shouldDropLoot` gate, after the equipment drops, as vanilla's `super.dropCustomDeathLoot` runs first.
pub fn drop_carried_block(server: &mut beichen_state::ServerState, eid: i32) {
    let carried = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => match mob.variant {
            MobVariant::Enderman { carried, .. } => carried,
            _ => None,
        },
        _ => None,
    };
    let Some(carried) = carried else { return };
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    let Some(pos) = server.entity_of(eid).map(|e| {
        BlockPos::new(e.pos.x.floor() as i32, e.pos.y.floor() as i32, e.pos.z.floor() as i32)
    }) else {
        return;
    };
    // `level.getCurrentDifficultyAt(blockPosition())` → `EnchantmentHelper.enchantItemFromProvider`.
    let special = crate::spawning::difficulty_instance(server, level, pos).special_multiplier();
    let mut axe = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:diamond_axe").expect("diamond axe"),
        count: 1,
        patch: Default::default(),
    };
    if let Some(random) = server.entity_random(eid) {
        mc_loot::enchant_item_from_provider(&mut axe, "minecraft:enderman_loot_drop", special, random);
    }
    let this_entity = crate::mobs::mob_entity_info(server, eid);
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let modifiers = server.core().item_modifiers.clone();
    let predicates = server.core().predicates.clone();
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let sequence = tables.block_random_sequence(carried);
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let drops = tables.block_drops_full(
        carried,
        Some(&axe),
        None,
        this_entity.as_ref(),
        None,
        None,
        Some(&enchantments),
        Some(&modifiers),
        Some(&predicates),
        Some(raining),
        Some(thundering),
        Some(day_time),
        &mut stream.rng(),
        false,
        false,
    );
    server.put_loot_stream(level, stream);
    for stack in drops {
        crate::entities::spawn_at_location(server, eid, stack);
    }
}


#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn look_goal_runs_on_the_even_selector_steps_only() {
        // `tickCount <= 1` always ticks the full selector.
        assert!(look_goal_ticks(0, 7));
        assert!(look_goal_ticks(1, 8));
        // Afterwards only `(tickCount + id)` even ticks run a non-every-tick goal.
        assert!(look_goal_ticks(10, 4));
        assert!(!look_goal_ticks(10, 5));
        assert!(look_goal_ticks(11, 5));
        let runs = (2..102).filter(|&t| look_goal_ticks(t, 3)).count();
        assert_eq!(runs, 50, "half of the ticks: teleportTime reaches 15 in 30 game ticks");
    }

    #[test]
    fn carved_pumpkin_is_a_gaze_disguise() {
        let pumpkin = mc_data::item::Item::from_name("minecraft:carved_pumpkin").expect("carved pumpkin");
        let helmet = mc_data::item::Item::from_name("minecraft:iron_helmet").expect("iron helmet");
        assert!(is_gaze_disguise(pumpkin));
        assert!(!is_gaze_disguise(helmet));
        assert!(!is_gaze_disguise(mc_data::item::Item::AIR));
    }

    #[test]
    fn teleport_towards_lands_on_the_target_side() {
        struct Fixed;
        impl TeleportDraws for Fixed {
            fn draw_double(&mut self) -> f64 {
                0.5
            }
            fn draw_int(&mut self, bound: i32) -> i32 {
                bound / 2
            }
        }
        // Target 20 blocks east at the same height: the destination is 16 blocks toward it.
        let feet = Vec3::new(0.0, 64.0, 0.0);
        let dest = teleport_towards_destination(feet, 2.9, Vec3::new(20.0, 64.0, 0.0), 64.0 + 1.45, &mut Fixed);
        assert!((dest.x - 16.0).abs() < 1e-6, "{dest:?}");
        assert!((dest.z).abs() < 1e-6);
    }
}
