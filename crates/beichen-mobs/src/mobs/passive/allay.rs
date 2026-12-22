//! Allay — `Allay` and `AllayAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The brain activities are ported as explicit per-tick steps in [`pre_tick`], in
//! vanilla's order (`Allay.customServerAiStep` → `AllayAi`'s CORE then IDLE
//! activities, then `Allay.tick`'s vibration ticker, then `Allay.aiStep`):
//! - CORE: the `LIKED_NOTEBLOCK_COOLDOWN_TICKS` and `ITEM_PICKUP_COOLDOWN_TICKS`
//!   countdowns (`CountDownCooldownTicks`, `AllayAi`).
//! - IDLE `GoToWantedItem` (`AllayAi`): the pickup pass ([`pickup_step`]).
//! - IDLE `GoAndGiveItemsToTarget`: the deposit pass ([`deposit_step`]) toward the
//!   liked note block (above it) or the liked player's eyes (`AllayAi`,
//!   `getItemDepositPosition`), throwing one item per tick within 3 blocks
//!   (`GoAndGiveItemsToTarget`), then `AllayAi.throwItem` (`AllayAi`).
//! - `VibrationSystem.Ticker.tick` with the allay's listener ([`deliver_vibrations`]);
//!   a note block play it hears calls `AllayAi.hearNoteblock` ([`hear_noteblock`]).
//! - `Allay.aiStep`: the jukebox stop check and the duplication cooldown.
//!
//! The item give/take and the amethyst-shard duplication are `Allay.mobInteract`
//! (`Allay`), reached from `interact::entity_interact`.
//!
//! Documented omissions:
//! - Steering is the direct velocity nudge the pickup pass always used, not the
//!   `WalkTarget` path/`FlyingMoveControl` pipeline; `GoAndGiveItemsToTarget`'s
//!   20-tick timeout and `StayCloseToTarget` are not modelled.
//! - The liked memories and cooldowns, the jukebox position and the duplication
//!   cooldown are not saved (vanilla keeps the memories in the brain's NBT); the
//!   vibration `listener` node does round-trip (`Allay.addAdditionalSaveData`,
//!   `Allay`), so a queued vibration survives a restart.
//! - The jukebox position and the liked memories are not saved (see above); the inventory
//!   (`SimpleContainer(1)`, `Allay`) is [`MobVariant::Allay`]'s `inventory` and round-trips as the
//!   `Inventory` list; the given item is the main-hand equipment.
//! - The jukebox dance listener is a direct call from the jukebox (no travel delay
//!   through the game-event queue); the 10-block radius is the same.

use beichen_world::allay_vibration::{self as av, AllayUser};
use beichen_world::game_event::GameEvent;
use beichen_world::vibration::{self, VibrationData};
use beichen_world::list_container::ListBackedContainer as _;
use mc_ai::util::{AirAndWaterRandomPos, HoverRandomPos};
use mc_ai::{Flag, Flags, Goal, GoalCtx};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_player::entity::living::{MobData, MobVariant, SLOT_MAINHAND};
use beichen_player::entity::store::{EntData, ITEM_DEFAULT_HEALTH};
use crate::mobs::interact::{spawn_offspring, InteractionResult};
use crate::mobs::{broadcast_mob_equipment, player_hand_stack, shrink_hand};
use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `Allay.MAX_WANTED_ITEM_DISTANCE_SQR` stand-in — the pickup radius.
const PICKUP_RANGE_SQR: f64 = 16.0 * 16.0;
/// The absorb reach (vanilla needs `distanceToSqr <= 2.25`).
const PICKUP_REACH: f64 = 1.5;
/// `AllayAi.TIME_TO_FORGET_NOTEBLOCK` (`AllayAi`).
const TIME_TO_FORGET_NOTEBLOCK: i32 = 600;
/// `AllayAi.ITEM_PICKUP_COOLDOWN_DURATION` (`AllayAi`, passed).
const ITEM_PICKUP_COOLDOWN_AFTER_THROWING: i32 = 60;
/// `GoAndGiveItemsToTarget.CLOSE_ENOUGH_DISTANCE_TO_TARGET` (`GoAndGiveItemsToTarget`).
const CLOSE_ENOUGH_DISTANCE_TO_TARGET: f64 = 3.0;
/// `GlobalPos.isCloseEnough(..., 1024)` (`AllayAi`).
const NOTEBLOCK_RANGE: f64 = 1024.0;
/// `AllayAi.getLikedPlayer`: `serverPlayer.closerThan(allay, 64.0)`.
const LIKED_PLAYER_RANGE: f64 = 64.0;
/// `Allay.resetDuplicationCooldown` (`Allay`).
const DUPLICATION_COOLDOWN: i64 = 6000;
/// `AllayAi.THROW_VELOCITY` (`AllayAi`).
const THROW_VELOCITY: Vec3 = Vec3 { x: 0.2, y: 0.3, z: 0.2 };
/// `BehaviorUtils.throwItem(…, 0.2F)` hand offset below the eye.
const THROW_HAND_OFFSET: f64 = 0.2;
/// The 3-argument `BehaviorUtils.throwItem` (`BehaviorUtils`): hand offset `0.3F` and velocity
/// `(0.30000001192092896)^3`, used by the take-back's `removeAllItems` throw (`Allay`).
const TAKE_BACK_HAND_OFFSET: f64 = 0.30000001192092896;
const TAKE_BACK_THROW_VELOCITY: Vec3 = Vec3 { x: 0.30000001192092896, y: 0.30000001192092896, z: 0.30000001192092896 };
/// `Allay.THROW_SOUND_PITCHES` (`Allay`).
const THROW_SOUND_PITCHES: [f32; 16] = [
    0.5625, 0.625, 0.75, 0.9375, 1.0, 1.0, 1.125, 1.25, 1.5, 1.875, 2.0, 2.25, 2.5, 3.0, 3.75, 4.0,
];
/// `GameEvent.JUKEBOX_PLAY` notification radius (`GameEvent`, the jukebox test
/// asserts 10): the dance listener's radius.
const JUKEBOX_RADIUS: f64 = 10.0;
/// `Allay.DATA_DANCING` / `DATA_CAN_DUPLICATE` entity-data indices (`Allay`).
const DATA_DANCING: u8 = 16;
const DATA_CAN_DUPLICATE: u8 = 17;

/// `Allay.registerGoals` (`Allay`) — brain-driven in vanilla; the look
/// goals keep the body tracking while [`pre_tick`] owns the behaviours.
/// Idle air-wander goal for `Allay` so an idle, non-dancing allay takes off
/// via `FlyingMoveControl` (setting `no_gravity = true`) instead of dropping to
/// the ground and freezing.
struct AllayWanderGoal;

impl Goal for AllayWanderGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.mob.allay_busy && ctx.nav.is_done() && ctx.random.next_int(10) == 0
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.mob.allay_busy && ctx.nav.is_in_progress()
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        const HALF_PI: f64 = 1.5707963705062866;
        let view = mc_rules::projectile::calculate_view_vector(ctx.mob.x_rot, ctx.mob.y_rot);
        let pos = HoverRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 8, 7, view.x, view.z, HALF_PI, 3, 1)
            .or_else(|| {
                AirAndWaterRandomPos::get_pos(ctx.mob, ctx.world, ctx.random, 8, 4, -2, view.x, view.z, HALF_PI)
            });
        if let Some(pos) = pos {
            ctx.nav.move_to_xyz(ctx.world, ctx.mob, pos.x, pos.y, pos.z, 1.0);
        }
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

pub fn register_goals(mob: &mut MobData) {
    // `Allay` ctor (`Allay`):
    // `this.moveControl = new FlyingMoveControl<>(this, 20, true)`.
    // `hoversInPlace = true` keeps `noGravity` on when there is no target, so
    // an idle allay hovers instead of dropping (`FlyingMoveControl`).
    mob.ai.controls.flying_move_control =
        Some(mc_ai::control::FlyingMoveControl::new(20, true));
    mob.ai.goals.add_goal(8, Box::new(AllayWanderGoal));
}

/// The allay's level, `None` for anything that is not a live allay.
pub fn allay_level(server: &beichen_state::ServerState, eid: i32) -> Option<LevelId> {
    let e = server.entity_of(eid)?;
    match &e.data {
        EntData::Mob(mob) if matches!(mob.variant, MobVariant::Allay { .. }) => {
            Some(server.entity_level(eid))
        }
        _ => None,
    }
}

fn mob_mut(server: &mut beichen_state::ServerState, eid: i32) -> Option<&mut MobData> {
    match &mut server.entity_of_mut(eid)?.data {
        EntData::Mob(m) => Some(m),
        _ => None,
    }
}

fn mob_ref(server: &beichen_state::ServerState, eid: i32) -> Option<&MobData> {
    match &server.entity_of(eid)?.data {
        EntData::Mob(m) => Some(m),
        _ => None,
    }
}

/// The allay's variant fields (`None` for any other entity).
fn variant_mut(server: &mut beichen_state::ServerState, eid: i32) -> Option<&mut MobVariant> {
    let m = mob_mut(server, eid)?;
    if matches!(m.variant, MobVariant::Allay { .. }) {
        Some(&mut m.variant)
    } else {
        None
    }
}

fn variant(server: &beichen_state::ServerState, eid: i32) -> Option<&MobVariant> {
    let m = mob_ref(server, eid)?;
    if matches!(m.variant, MobVariant::Allay { .. }) {
        Some(&m.variant)
    } else {
        None
    }
}

/// The allay's feet (`Entity.position()`); the entity store keeps the box centre.
fn feet(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    server.entity_of(eid).map(|e| e.feet_pos())
}

/// `Entity.getEyeHeight` for the allay: `EntityTypes.ALLAY` is `sized(0.35F, 0.6F).eyeHeight(0.36F)`
/// (`EntityTypes`), not the `0.85 * height` default.
fn eye_height(server: &beichen_state::ServerState, eid: i32) -> f64 {
    mob_ref(server, eid).map_or(0.36, |m| m.eye_height() as f64)
}

/// The block cell containing `p` (`BlockPos.containing`).
fn block_at(p: Vec3) -> BlockPos {
    BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32)
}

fn center_of(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5)
}

fn distance(a: Vec3, b: Vec3) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// The allay's per-tick brain pass (see the module docs for the vanilla order).
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(level) = allay_level(server, eid) else {
        return;
    };
    // `Allay.aiStep`: passive self-regeneration heals 1 HP every 10 ticks (2 HP/s).
    let regen = server.entity_of(eid).is_some_and(|e| e.tick_count % 10 == 0)
        && mob_mut(server, eid).is_some_and(|m| !m.living.is_dead_or_dying() && m.living.health < m.living.max_health());
    if regen {
        crate::mobs::heal_mob(server, eid, 1.0);
    }
    count_down_cooldowns(server, eid);
    sync_vibration_listener(server, eid);
    deliver_vibrations(server, eid, level);
    let pickup_active = pickup_step(server, eid);
    let deposit_active = if !pickup_active {
        deposit_step(server, eid, level)
    } else {
        false
    };
    ai_step_tail(server, eid, level);
    let dancing = matches!(variant(server, eid), Some(MobVariant::Allay { dancing: true, .. }));
    let busy = dancing || pickup_active || deposit_active;
    if let Some(m) = mob_mut(server, eid) {
        m.ai.state.allay_busy = busy;
    }
}

/// `CountDownCooldownTicks` (CORE, `AllayAi`): decrement, and the memory is
/// erased when it reaches zero. The liked-note-block memory expires with its
/// cooldown (`AllayAi.TIME_TO_FORGET_NOTEBLOCK`): once the cooldown runs out
/// the position is forgotten too, so a later note block play can like a
/// different block (the deposit pass's own erase covers only the other
/// disqualifiers, and it runs only while an item is carried).
fn count_down_cooldowns(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(MobVariant::Allay {
        liked_noteblock,
        liked_noteblock_cooldown,
        item_pickup_cooldown,
        ..
    }) = variant_mut(server, eid)
    else {
        return;
    };
    let was_on_cooldown = liked_noteblock_cooldown.is_some();
    *liked_noteblock_cooldown = tick_down(*liked_noteblock_cooldown);
    if was_on_cooldown && liked_noteblock_cooldown.is_none() {
        *liked_noteblock = None;
    }
    *item_pickup_cooldown = tick_down(*item_pickup_cooldown);
}

fn tick_down(cooldown: Option<i32>) -> Option<i32> {
    cooldown.map(|n| n - 1).filter(|n| *n > 0)
}

/// The pickup pass (`GoToWantedItem`, `AllayAi`): find the nearest item the allay wants inside the
/// pickup radius, nudge toward it and absorb it into the inventory on contact. `false` when no item is
/// targeted (the deposit pass may run).
///
/// `Allay.canPickUpLoot` (`Allay`) needs no pickup cooldown and an item in the main hand, and
/// `Allay.wantsToPickUp` (`Allay`) also needs `MOB_GRIEFING`, `inventory.canAddItem` on the
/// one-slot `SimpleContainer` (`Allay`) and `allayConsidersItemEqual` against the main-hand item.
/// `InventoryCarrier.pickUpItem` (`InventoryCarrier`) then `addItem`s the item entity's stack as it
/// is (components included) and leaves the remainder on the ground.
fn pickup_step(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    if on_pickup_cooldown(server, eid)
        || !beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::MOB_GRIEFING)
    {
        return false;
    }
    let Some(pos) = server.entity_of(eid).map(|e| e.pos) else { return false };
    let level = server.entity_level(eid);
    let mut best: Option<(i32, Vec3)> = None;
    let mut best_d2 = f64::MAX;
    {
        let Some(EntData::Mob(mob)) = server.entity_of(eid).map(|e| &e.data) else { return false };
        let held = &mob.living.equipment[SLOT_MAINHAND];
        let MobVariant::Allay { inventory, .. } = &mob.variant else { return false };
        if held.is_empty() {
            return false;
        }
        for e in server.level(level).entities.iter() {
            if e.removed {
                continue;
            }
            let EntData::Item { stack, pickup_delay, .. } = &e.data else { continue };
            if *pickup_delay > 0 {
                continue;
            }
            if !inventory.can_add_item(stack) || !considers_equal(held, stack) {
                continue;
            }
            let dx = e.pos.x - pos.x;
            let dy = e.pos.y - pos.y;
            let dz = e.pos.z - pos.z;
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 > PICKUP_RANGE_SQR {
                continue;
            }
            if d2 < best_d2 {
                best_d2 = d2;
                best = Some((e.eid, Vec3::new(dx, dy, dz)));
            }
        }
    }
    let Some((item_eid, delta)) = best else { return false };
    let dist = (delta.x * delta.x + delta.y * delta.y + delta.z * delta.z).sqrt();
    if dist <= PICKUP_REACH {
        let Some(item_stack) = server.entity_of(item_eid).and_then(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.clone()),
            _ => None,
        }) else {
            return true;
        };
        if !beichen_gameplay_world::entity_events::pickup_allowed(server, eid, item_eid) {
            return true;
        }
        // `InventoryCarrier.pickUpItem` (`InventoryCarrier`): `onItemPickup` (the
        // `THROWN_ITEM_PICKED_UP_BY_ENTITY` trigger runs before the shrink), `addItem`, then `take`.
        let thrower = beichen_gameplay_world::advancements::item_thrower(server, item_eid);
        beichen_gameplay_world::advancements::item_picked_up(server, eid, &item_stack, thrower);
        let count = item_stack.count;
        let left = match variant_mut(server, eid) {
            Some(MobVariant::Allay { inventory, .. }) => inventory.add_item(&item_stack).count,
            _ => count,
        };
        // `mob.take(itemEntity, count - remainder.getCount())` (`LivingEntity`): the
        // take-item packet to the item's trackers. The pickup sound is the client's; `entity.allay.item_taken`
        // is only the give/take-back sound (`Allay`).
        if left < count {
            crate::entities::send_take_item_entity_to_trackers(server, item_eid, eid, count - left);
        }
        if left <= 0 {
            crate::entities::remove_entity_with_cause(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
        } else if let Some(e) = server.entity_of_mut(item_eid) {
            if let EntData::Item { stack, .. } = &mut e.data {
                stack.count = left;
            }
            // The count is entity metadata slot 8 (`ItemEntity.ITEM`, `ItemEntity`).
            let stack = match &e.data {
                EntData::Item { stack, .. } => stack.clone(),
                _ => return true,
            };
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                8,
                mc_protocol::metadata::EntityDataValue::ItemStack(mc_protocol::item::Slot(Some(stack))),
            ));
            e.meta_rev += 1;
        }
        return true;
    }
    // Fly toward the item (the `GoToWantedItem` move-control stand-in).
    let len = (delta.x * delta.x + delta.z * delta.z).sqrt().max(1.0e-6);
    if let Some(e) = server.entity_of_mut(eid) {
        e.no_gravity = true;
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.navigation.stop();
        }
        e.vel.x += delta.x / len * 0.22;
        e.vel.z += delta.z / len * 0.22;
        e.vel.y += (delta.y * 0.2).clamp(-0.12, 0.12);
    }
    true
}

/// `Allay.allayConsidersItemEqual` (`Allay`): the same item and equal `POTION_CONTENTS`
/// (both absent counts as equal); every other component is ignored.
fn considers_equal(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item && a.patch.get(mc_data::components::POTION_CONTENTS) == b.patch.get(mc_data::components::POTION_CONTENTS)
}

fn on_pickup_cooldown(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(variant(server, eid), Some(MobVariant::Allay { item_pickup_cooldown: Some(_), .. }))
}

/// A `GoAndGiveItemsToTarget` target: the walk/look position and the cell `onItemThrown`
/// reports (`PositionTracker.currentPosition` / `currentBlockPosition`).
#[derive(Clone, Copy)]
struct DepositTarget {
    position: Vec3,
    block: BlockPos,
}

/// `GoAndGiveItemsToTarget` (IDLE): with an item held and a target, fly to it and
/// throw one item per tick while within 3 blocks of the target (`GoAndGiveItemsToTarget`).
fn deposit_step(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) -> bool {
    if !has_item_to_throw(server, eid) {
        return false;
    }
    let Some(target) = deposit_target(server, eid, level) else { return false };
    let Some(feet) = feet(server, eid) else { return false };
    let eye = Vec3::new(feet.x, feet.y + eye_height(server, eid), feet.z);
    let to_target = Vec3::new(target.position.x - eye.x, target.position.y - eye.y, target.position.z - eye.z);
    if distance(target.position, eye) < CLOSE_ENOUGH_DISTANCE_TO_TARGET {
        throw_one(server, eid, level, target);
        return true;
    }
    // `setWalkAndLookTargetMemories(body, tracker, 2.25F, 3)`: the deposit speed is the
    // pickup stand-in scaled by 2.25 / 1.75 (`AllayAi`, the 2.25F deposit speed).
    let len = (to_target.x * to_target.x + to_target.z * to_target.z).sqrt().max(1.0e-6);
    let step = 0.22 * (2.25 / 1.75);
    if let Some(e) = server.entity_of_mut(eid) {
        e.no_gravity = true;
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.navigation.stop();
        }
        e.vel.x += to_target.x / len * step;
        e.vel.z += to_target.z / len * step;
        e.vel.y += (to_target.y * 0.2).clamp(-0.12, 0.12);
    }
    true
}

/// `getItemDepositPosition` (`AllayAi`): the liked note block while it still
/// qualifies (`shouldDepositItemsAtLikedNoteblock`), else the liked player.
fn deposit_target(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) -> Option<DepositTarget> {
    let liked_noteblock = match variant(server, eid) {
        Some(MobVariant::Allay { liked_noteblock, .. }) => *liked_noteblock,
        _ => None,
    };
    if let Some((nb_level, nb_pos)) = liked_noteblock {
        if deposit_at_noteblock(server, eid, level, nb_level, nb_pos) {
            let above = BlockPos::new(nb_pos.x, nb_pos.y + 1, nb_pos.z);
            return Some(DepositTarget { position: bottom_center(above), block: above });
        }
        // `brain.eraseMemory(LIKED_NOTEBLOCK_POSITION)` (`AllayAi`).
        if let Some(MobVariant::Allay { liked_noteblock, .. }) = variant_mut(server, eid) {
            *liked_noteblock = None;
        }
    }
    let (_, player) = liked_player(server, eid)?;
    let eye = Vec3::new(player.pos.x, player.pos.y + beichen_player::pose_eye_height(player.pose), player.pos.z);
    Some(DepositTarget { position: eye, block: block_at(eye) })
}

/// `Vec3.atBottomCenterOf` (`BlockPosTracker.currentPosition`).
fn bottom_center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5)
}

/// `AllayAi.shouldDepositItemsAtLikedNoteblock` (`AllayAi`).
fn deposit_at_noteblock(server: &beichen_state::ServerState, eid: i32, level: LevelId, nb_level: LevelId, nb_pos: BlockPos) -> bool {
    let has_cooldown = matches!(
        variant(server, eid),
        Some(MobVariant::Allay { liked_noteblock_cooldown: Some(_), .. })
    );
    let Some(feet) = feet(server, eid) else { return false };
    nb_level == level
        && distance(feet, center_of(nb_pos)) < NOTEBLOCK_RANGE
        && server.level(level).world.block_state(nb_pos).block().name() == "minecraft:note_block"
        && has_cooldown
}

/// `AllayAi.getLikedPlayer` (`AllayAi`): the liked player's uuid resolved to
/// a live survival or creative player in the allay's level, within 64 blocks.
fn liked_player(server: &beichen_state::ServerState, eid: i32) -> Option<(i32, &beichen_player::Player)> {
    let uuid = match variant(server, eid)? {
        MobVariant::Allay { liked_player: Some(u), .. } => *u,
        _ => return None,
    };
    let level = server.entity_level(eid);
    let allay = feet(server, eid)?;
    let (pid, p) = server.players().players.iter().find(|(_, p)| p.identity.uuid == uuid)?;
    let listed = p.gamemode == beichen_player::GAMEMODE_SURVIVAL
        || p.gamemode == beichen_player::GAMEMODE_CREATIVE;
    if !listed || p.level != level || distance(p.pos, allay) >= LIKED_PLAYER_RANGE {
        return None;
    }
    Some((*pid, p))
}

/// `BehaviorUtils.throwItem(body, item, depositPosition + (0,1,0), throwVelocity, 0.2F)`
/// for one item out of the inventory (`removeItem(0, 1)`, `AllayAi`), then `throwItem` and the
/// pickup cooldown (`GoAndGiveItemsToTarget`).
fn throw_one(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, target: DepositTarget) {
    if server.listens(beichen_state::hooks::EventKind::EntityDropItem) && server.has_game() {
        let Some(mut offered) = inventory_slot0(server, eid).filter(|s| !s.is_empty()) else { return };
        offered.count = 1;
        if !beichen_gameplay_world::entity_events::allowed(server,
            beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &offered })
        {
            return;
        }
    }
    let Some(stack) = take_one_from_inventory(server, eid) else { return };
    throw_item(
        server,
        eid,
        level,
        stack.clone(),
        Vec3::new(target.position.x, target.position.y + 1.0, target.position.z),
        THROW_HAND_OFFSET,
        THROW_VELOCITY,
    );
    on_item_thrown(server, eid, level, &stack, target.block);
    if let Some(MobVariant::Allay { item_pickup_cooldown, .. }) = variant_mut(server, eid) {
        *item_pickup_cooldown = Some(ITEM_PICKUP_COOLDOWN_AFTER_THROWING);
    }
}

/// The inventory's only slot.
fn inventory_slot0(server: &beichen_state::ServerState, eid: i32) -> Option<ItemStack> {
    match variant(server, eid)? {
        MobVariant::Allay { inventory, .. } => Some(inventory.get_item(0).clone()),
        _ => None,
    }
}

/// `AllayAi.hasItemToThrow` (`AllayAi`): `!getInventory().isEmpty()`, tested by reference.
fn has_item_to_throw(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(variant(server, eid), Some(MobVariant::Allay { inventory, .. }) if !inventory.is_empty())
}

/// `Container.removeItem(0, 1)` on the inventory: one item out, the slot cleared when it was the last one.
fn take_one_from_inventory(server: &mut beichen_state::ServerState, eid: i32) -> Option<ItemStack> {
    let MobVariant::Allay { inventory, .. } = variant_mut(server, eid)? else { return None };
    let one = inventory.remove_item(0, 1);
    (!one.is_empty()).then_some(one)
}

/// `getInventory().removeAllItems()` (`SimpleContainer.removeAllItems`): every non-empty stack, the slots cleared.
pub fn remove_all_inventory_items(server: &mut beichen_state::ServerState, eid: i32) -> Vec<ItemStack> {
    let Some(MobVariant::Allay { inventory, .. }) = variant_mut(server, eid) else { return Vec::new() };
    let mut out = Vec::new();
    for slot in 0..inventory.container_size() as usize {
        let taken = inventory.remove_item_no_update(slot);
        if !taken.is_empty() {
            out.push(taken);
        }
    }
    out
}

/// `BehaviorUtils.throwItem` (`BehaviorUtils`): the item leaves the hand at
/// `eyeY - hand_offset`, its velocity is the unit vector toward the target scaled per axis by
/// `throw_velocity`, and it spawns with `setDefaultPickUpDelay` (10). The deposit throw passes
/// (0.2, `THROW_VELOCITY`) (`AllayAi`), the take-back the 3-argument overload's (0.3, 0.3^3)
/// (`BehaviorUtils`).
fn throw_item(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: LevelId,
    stack: ItemStack,
    target: Vec3,
    hand_offset: f64,
    throw_velocity: Vec3,
) {
    let Some(feet) = feet(server, eid) else { return };
    let eye_y = feet.y + eye_height(server, eid);
    let hand_y = eye_y - hand_offset;
    let delta = Vec3::new(target.x - feet.x, target.y - feet.y, target.z - feet.z);
    let len = (delta.x * delta.x + delta.y * delta.y + delta.z * delta.z).sqrt();
    let vel = if len < 1.0e-5 {
        Vec3::new(0.0, 0.0, 0.0)
    } else {
        Vec3::new(
            delta.x / len * throw_velocity.x,
            delta.y / len * throw_velocity.y,
            delta.z / len * throw_velocity.z,
        )
    };
    // The port stores the box centre; the item's half height lifts the feet point.
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    // `itemEntity.setThrower(thrower)` (`BehaviorUtils`): the item's owner is the allay, so a
    // player who picks it up raises `thrown_item_picked_up_by_player` with the allay as the entity.
    let thrower = server.entity_of(eid).map(|e| e.uuid);
    crate::entities::spawn_entity(
        server,
        level,
        EntData::Item {
            stack,
            // `ItemEntity.setDefaultPickUpDelay` (`BehaviorUtils`, `ItemEntity`): 10.
            pickup_delay: 10,
            age: 0,
            thrower,
            target: None,
            health: ITEM_DEFAULT_HEALTH,
        },
        Vec3::new(feet.x, hand_y + half_y, feet.z),
        vel,
        0.0,
        0.0,
        Some(eid),
    );
}

/// `AllayAi.throwItem` (`AllayAi`): `ALLAY_DROP_ITEM_ON_BLOCK` for the
/// liked player at the cell below the target, and the throw sound on every 7th game
/// tick with probability 0.9.
fn on_item_thrown(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, stack: &ItemStack, target: BlockPos) {
    let liked = liked_player(server, eid).map(|(p, _)| p);
    if let Some(player) = liked {
        let below = BlockPos::new(target.x, target.y - 1, target.z);
        beichen_gameplay_world::advancements::allay_drop_item_on_block(server, player, below, stack);
    }
    let game_time = server.level(level).world_ticks.game_time();
    if game_time % 7 == 0 {
        let rng = &mut server.level_mut(level).world_ticks.random;
        if rng.next_double() < 0.9 {
            let pitch = THROW_SOUND_PITCHES[rng.next_int_bound(THROW_SOUND_PITCHES.len() as i32) as usize];
            if let Some(pos) = feet(server, eid) {
                crate::entities::broadcast_sound(
                    server,
                    level,
                    "minecraft:entity.allay.item_thrown",
                    pos,
                    SoundSource::Neutral,
                    1.0,
                    pitch,
                );
            }
        }
    }
}

/// `AllayAi.hearNoteblock` (`AllayAi`): an empty memory takes the note block
/// with a 600-tick cooldown; the liked block refreshes its cooldown.
pub fn hear_noteblock(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, pos: BlockPos) {
    let Some(MobVariant::Allay { liked_noteblock, liked_noteblock_cooldown, .. }) = variant_mut(server, eid)
    else {
        return;
    };
    match *liked_noteblock {
        None => {
            *liked_noteblock = Some((level, pos));
            *liked_noteblock_cooldown = Some(TIME_TO_FORGET_NOTEBLOCK);
        }
        Some((l, p)) if l == level && p == pos => {
            *liked_noteblock_cooldown = Some(TIME_TO_FORGET_NOTEBLOCK);
        }
        Some(_) => {}
    }
}

/// `Allay.mobInteract` (`Allay`): with the allay dancing, an amethyst shard
/// (`#duplicates_allays`) duplicates it; an empty allay takes one item from the hand and
/// remembers the player as liked; an empty main hand takes the item back.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    let held = player_hand_stack(server, player_id, hand as i32).filter(|s| !s.is_empty());
    let in_hand = mob_ref(server, eid).map(|m| m.living.equipment[SLOT_MAINHAND].clone()).unwrap_or_else(empty_stack);
    let creative = server
        .players().players
        .get(&player_id)
        .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
    let (dancing, can_duplicate) = match variant(server, eid) {
        Some(MobVariant::Allay { dancing, can_duplicate, .. }) => (*dancing, *can_duplicate),
        _ => return InteractionResult::Pass,
    };
    let level = server.entity_level(eid);

    if let Some(stack) = &held {
        if dancing && can_duplicate && mc_data::tags::item_contains("duplicates_allays", stack.item.0) {
            duplicate_allay(server, eid, level);
            crate::entities::broadcast_entity_event(server, eid, 18);
            crate::entities::broadcast_sound(
                server,
                level,
                "minecraft:block.amethyst_block.chime",
                player_feet(server, player_id),
                SoundSource::Neutral,
                2.0,
                1.0,
            );
            if !creative {
                shrink_hand(server, player_id, hand as i32, 1);
            }
            return InteractionResult::Success;
        }
    }

    if in_hand.is_empty() {
        if let Some(stack) = held {
            let give = ItemStack { item: stack.item, count: 1, patch: stack.patch.clone() };
            if let Some(mob) = mob_mut(server, eid) {
                mob.living.equipment[SLOT_MAINHAND] = give;
            }
            broadcast_mob_equipment(server, eid);
            if !creative {
                shrink_hand(server, player_id, hand as i32, 1);
            }
            crate::entities::broadcast_sound(
                server,
                level,
                "minecraft:entity.allay.item_given",
                feet(server, eid).unwrap_or_default(),
                SoundSource::Neutral,
                2.0,
                1.0,
            );
            let uuid = server.players().players.get(&player_id).map(|p| p.identity.uuid);
            if let (Some(uuid), Some(MobVariant::Allay { liked_player, .. })) = (uuid, variant_mut(server, eid)) {
                *liked_player = Some(uuid);
            }
            return InteractionResult::Success;
        }
    }

    if !in_hand.is_empty() && hand == 0 && held.is_none() {
        if let Some(mob) = mob_mut(server, eid) {
            mob.living.equipment[SLOT_MAINHAND] = ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: Default::default() };
        }
        broadcast_mob_equipment(server, eid);
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:entity.allay.item_taken",
            feet(server, eid).unwrap_or_default(),
            SoundSource::Neutral,
            2.0,
            1.0,
        );
        // `this.swing(MAIN_HAND, itemInHand.getInteractAnimation())` (`Allay`).
        // Every item's interact animation is the `SwingAnimation.DEFAULT` prototype value
        // (`DataComponents`, WHACK / 6), so the default pair is exact in 26.3.
        crate::mobs::swing_animation_packet(
            server,
            eid,
            0,
            (
                mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_WHACK,
                mc_protocol::packets::play_clientbound_world::SWING_ANIMATION_DEFAULT_DURATION,
            ),
        );
        // `for (ItemStack s : getInventory().removeAllItems()) BehaviorUtils.throwItem(this, s, position())`
        // (`Allay`): the collected items are thrown out; the target is the allay itself, so
        // the throw vector is zero.
        let here = feet(server, eid).unwrap_or_default();
        for stack in remove_all_inventory_items(server, eid) {
            throw_item(server, eid, level, stack, here, TAKE_BACK_HAND_OFFSET, TAKE_BACK_THROW_VELOCITY);
        }
        if let Some(MobVariant::Allay { liked_player, .. }) = variant_mut(server, eid) {
            *liked_player = None;
        }
        // `player.addItem(itemInHand)` (`Allay`, `Player.addItem`): a full inventory's leftover
        // is `player.drop(stack, false)`, the player's own non-random throw.
        let leftover = server.players_mut().players.get_mut(&player_id).and_then(|p| p.inventory.add(in_hand));
        if let Some(stack) = leftover {
            crate::entities::drop_item(server, player_id, stack, false, 40);
        }
        return InteractionResult::Success;
    }
    InteractionResult::Pass
}

fn player_feet(server: &beichen_state::ServerState, player_id: i32) -> Vec3 {
    server.players().players.get(&player_id).map(|p| p.pos).unwrap_or_default()
}

fn empty_stack() -> ItemStack {
    ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: Default::default() }
}


/// `Allay.duplicateAllay` (`Allay`): `EntityTypes.ALLAY.create(level, BREEDING)`,
/// `snapTo(this.position())`, `setPersistenceRequired()`, `resetDuplicationCooldown()` on the
/// copy and on the parent, then `addFreshEntity` — `finalizeSpawn` never runs, so the copy keeps
/// the constructor's `leftHanded = false` (`Mob.finalizeSpawn` would roll it at 5 %). A create
/// that returns nothing (`EntityType`) leaves the parent's cooldown alone: vanilla's
/// two resets live inside the `allay != null` branch.
fn duplicate_allay(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let Some(at) = feet(server, eid) else { return };
    if let Some(child) = spawn_offspring(server, level, "minecraft:allay", at, "breeding") {
        if let Some(m) = mob_mut(server, child) {
            m.persistence_required = true;
        }
        set_duplication_cooldown(server, child, DUPLICATION_COOLDOWN);
        set_duplication_cooldown(server, eid, DUPLICATION_COOLDOWN);
    }
}

/// `Allay.setDuplicationCooldown` (`Allay`): `DATA_CAN_DUPLICATE` mirrors
/// whether the cooldown has run out.
fn set_duplication_cooldown(server: &mut beichen_state::ServerState, eid: i32, cooldown: i64) {
    let Some(MobVariant::Allay { duplication_cooldown, can_duplicate, .. }) = variant_mut(server, eid) else {
        return;
    };
    *duplication_cooldown = cooldown;
    let now = cooldown == 0;
    if *can_duplicate == now {
        return;
    }
    *can_duplicate = now;
    push_bool_meta(server, eid, DATA_CAN_DUPLICATE, now);
}

/// `Allay.setDancing` (`Allay`): the `DATA_DANCING` flag, pushed to the
/// trackers when it changes.
fn set_dancing(server: &mut beichen_state::ServerState, eid: i32, dancing: bool) {
    let Some(MobVariant::Allay { dancing: d, .. }) = variant_mut(server, eid) else { return };
    if *d == dancing {
        return;
    }
    *d = dancing;
    push_bool_meta(server, eid, DATA_DANCING, dancing);
}

fn push_bool_meta(server: &mut beichen_state::ServerState, eid: i32, index: u8, value: bool) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            index,
            mc_protocol::metadata::EntityDataValue::Boolean(value),
        ));
    }
}

/// `Allay.setJukeboxPlaying` (`Allay`).
fn set_jukebox_playing(server: &mut beichen_state::ServerState, eid: i32, jukebox: BlockPos, playing: bool) {
    let (dancing, current) = match variant(server, eid) {
        Some(MobVariant::Allay { dancing, jukebox_pos, .. }) => (*dancing, *jukebox_pos),
        _ => return,
    };
    if playing {
        if !dancing {
            if let Some(MobVariant::Allay { jukebox_pos, .. }) = variant_mut(server, eid) {
                *jukebox_pos = Some(jukebox);
            }
            set_dancing(server, eid, true);
        }
    } else if current.map_or(true, |c| c == jukebox) {
        if let Some(MobVariant::Allay { jukebox_pos, .. }) = variant_mut(server, eid) {
            *jukebox_pos = None;
        }
        set_dancing(server, eid, false);
    }
}

/// The jukebox's `JUKEBOX_PLAY` / `JUKEBOX_STOP_PLAY` reach the allays within the
/// listener radius of the source (`Allay.JukeboxListener`, `Allay`).
pub fn jukebox_event(server: &mut beichen_state::ServerState, level: LevelId, source: BlockPos, playing: bool) {
    let center = center_of(source);
    let near: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Allay { .. })))
        .filter(|e| distance(e.feet_pos(), center) < JUKEBOX_RADIUS)
        .map(|e| e.eid)
        .collect();
    for eid in near {
        set_jukebox_playing(server, eid, source, playing);
    }
}

/// `Allay.aiStep` (`Allay`) tail: the dance stops when the jukebox is gone
/// or out of range (checked every 20 ticks), and the duplication cooldown counts down.
fn ai_step_tail(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let tick = server.core().tick_count;
    let (dancing, jukebox, duplication) = match variant(server, eid) {
        Some(MobVariant::Allay { dancing, jukebox_pos, duplication_cooldown, .. }) => {
            (*dancing, *jukebox_pos, *duplication_cooldown)
        }
        _ => return,
    };
    if dancing && tick % 20 == 0 && should_stop_dancing(server, eid, level, jukebox) {
        if let Some(MobVariant::Allay { jukebox_pos, .. }) = variant_mut(server, eid) {
            *jukebox_pos = None;
        }
        set_dancing(server, eid, false);
    }
    if duplication > 0 {
        set_duplication_cooldown(server, eid, duplication - 1);
    }
}

/// `Allay.shouldStopDancing` (`Allay`).
fn should_stop_dancing(server: &beichen_state::ServerState, eid: i32, level: LevelId, jukebox: Option<BlockPos>) -> bool {
    let Some(jb) = jukebox else { return true };
    let Some(feet) = feet(server, eid) else { return true };
    let in_range = distance(center_of(jb), feet) < JUKEBOX_RADIUS;
    let is_jukebox = server.level(level).world.block_state(jb).block().name() == "minecraft:jukebox";
    // A record ejected mid-song posts `JUKEBOX_STOP_PLAY` from the jukebox's own path,
    // which has no allay handle; the song player's state is the same signal.
    let playing = server.level(level).world.jukebox(jb).is_some_and(|j| j.player.is_playing());
    !in_range || !is_jukebox || !playing
}

// ---------------------------------------------------------------------------
// Vibration listener — `Allay.VibrationUser` (`Allay`).
// ---------------------------------------------------------------------------

/// `Allay.VibrationUser.canReceiveVibration` (`Allay`): not while `NoAI`;
/// with no liked note block any note block is heard, else only the liked cell.
fn receive_user(server: &beichen_state::ServerState, eid: i32, source_pos: Vec3) -> AllayUser {
    let level = server.entity_level(eid);
    let no_ai = mob_ref(server, eid).is_some_and(|m| m.no_ai);
    let cell = block_at(source_pos);
    let can_receive = !no_ai
        && match variant(server, eid) {
            Some(MobVariant::Allay { liked_noteblock: None, .. }) => true,
            Some(MobVariant::Allay { liked_noteblock: Some((l, p)), .. }) => {
                *l == level
                    && distance(feet(server, eid).unwrap_or(source_pos), center_of(*p)) < NOTEBLOCK_RANGE
                    && *p == cell
            }
            _ => false,
        };
    AllayUser { eid, position: eye_position(server, eid).unwrap_or(source_pos), can_receive }
}

/// The allay's eye position: the listener source (`EntityPositionSource(allay,
/// getEyeHeight())`).
fn eye_position(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    feet(server, eid).map(|f| Vec3::new(f.x, f.y + eye_height(server, eid), f.z))
}

/// Re-registers the allay's listener at its block section and eye (`Entity
/// .updateDynamicGameEventListener`), the warden's convention.
pub fn sync_vibration_listener(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(level) = allay_level(server, eid) else { return };
    let Some(f) = feet(server, eid) else { return };
    let eye = Vec3::new(f.x, f.y + eye_height(server, eid), f.z);
    server
        .level_mut(level)
        .world
        .sync_entity_game_event_listener(eid, av::listener(eid, block_at(f), eye));
}

/// The allay's vibration delivery: queued candidates through `handle_game_event`, the
/// ticker, then the `onReceiveVibration` calls (`Allay.tick`).
fn deliver_vibrations(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let mut data = take_vibration(server, eid);
    for c in server.level_mut(level).world.take_allay_vibrations(eid) {
        let user = receive_user(server, eid, c.source_pos);
        vibration::handle_game_event(
            &mut server.level_mut(level).world,
            &mut data,
            &user,
            c.event,
            &c.ctx,
            c.source,
            c.source_pos,
            c.game_time,
        );
    }
    let tick_user = AllayUser {
        eid,
        position: eye_position(server, eid).unwrap_or(Vec3::new(0.0, 0.0, 0.0)),
        can_receive: false,
    };
    vibration::tick(&mut server.level_ctx(level), &mut data, &tick_user);
    put_vibration(server, eid, data);
    for r in server.level_mut(level).world.take_allay_receives(eid) {
        if r.event == GameEvent::NOTE_BLOCK_PLAY {
            hear_noteblock(server, eid, level, r.pos);
        }
    }
}

fn take_vibration(server: &mut beichen_state::ServerState, eid: i32) -> VibrationData {
    match variant_mut(server, eid) {
        Some(MobVariant::Allay { vibration, .. }) => std::mem::take(vibration),
        _ => VibrationData::default(),
    }
}

fn put_vibration(server: &mut beichen_state::ServerState, eid: i32, data: VibrationData) {
    if let Some(MobVariant::Allay { vibration, .. }) = variant_mut(server, eid) {
        *vibration = data;
    }
}

/// The allay's listener is gone with the allay: the sweep in `warden.rs` covers both
/// listener kinds through [`vibration_listener_level`].
pub fn vibration_listener_level(server: &beichen_state::ServerState, eid: i32) -> Option<LevelId> {
    allay_level(server, eid)
}
