//! Elytra gliding — the server half of `LivingEntity`/`Player` fall flying.
//!
//! Vanilla anchors:
//! - `ServerGamePacketListenerImpl` START_FALL_FLYING
//!   (`ServerGamePacketListenerImpl`):
//!   `if (!player.tryToStartFallFlying()) player.stopFallFlying();`
//! - `Player.tryToStartFallFlying` (`Player`):
//!   `!isFallFlying() && canGlide() && !isInWater()` → `startFallFlying()`
//!   (`setSharedFlag(7, true)`).
//! - `LivingEntity.canGlide` (`LivingEntity`): not on ground,
//!   not a passenger, no levitation, and any `EquipmentSlot.VALUES` entry
//!   satisfying `canGlideUsing`; `Player.canGlide` adds `!abilities.flying`
//!   (`Player`).
//! - `LivingEntity.canGlideUsing` (`LivingEntity`): the stack
//!   has the `glider` component, its `equippable.slot` IS that slot, and it
//!   is not one point from breaking.
//! - `LivingEntity.updateFallFlying` (`LivingEntity`): clamps
//!   the fall distance, stops on `!canGlide`, damages one gliding stack every
//!   20 ticks of `fallFlyTicks + 1` and emits `ELYTRA_GLIDE` every 10.
//! - `LivingEntity.stopFallFlying` (`LivingEntity`): the flag
//!   is written true then false so the client sees the change.
//! - `LivingEntity.tick`'s counter (`LivingEntity`) and
//!   `travel`'s dispatch, with the glide integration in
//!   `mc_physics::glide` (`LivingEntity`).
//!
//! Cost per gliding entity per tick: `canGlide` walks at most 8 equipment
//! slots (players 6), each an O(1) component probe; `updateFallFlying` adds
//! one `ELYTRA_GLIDE` game event every 10 ticks (one registry post, no
//! packet) and a durability write every 20. The glide step is one
//! `mc_physics::collide` sweep and no allocation. Nothing here is O(players).

use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use beichen_player::entity::store::EntData;
use mc_data::math::Vec3;
use beichen_player::{pose, shared_flags, Player};
use beichen_world::LevelAccess as _;
use mc_protocol::item::{DataComponent, EquipmentSlot, ItemStack};

/// `EquipmentSlot.VALUES` (`EquipmentSlot`) in declaration order.
/// `canGlide` walks this list, so the order fixes which glider
/// `Util.getRandom` can pick when several stacks carry the component.
const VALUES: [EquipmentSlot; 8] = [
    EquipmentSlot::MainHand,
    EquipmentSlot::OffHand,
    EquipmentSlot::Feet,
    EquipmentSlot::Legs,
    EquipmentSlot::Chest,
    EquipmentSlot::Head,
    EquipmentSlot::Body,
    EquipmentSlot::Saddle,
];

/// `ItemStack.nextDamageWillBreak()` (`ItemStack`):
/// `isDamageableItem() && getDamageValue() >= getMaxDamage() - 1`.
pub fn next_damage_will_break(stack: &ItemStack) -> bool {
    let max = beichen_menu::max_damage(stack);
    beichen_menu::is_damageable(stack) && beichen_menu::damage(stack) >= max - 1
}

/// `LivingEntity.canGlideUsing(stack, slot)` (`LivingEntity`).
pub fn can_glide_using(stack: &ItemStack, slot: EquipmentSlot) -> bool {
    if !beichen_menu::has_component_id(stack, mc_data::components::GLIDER) {
        return false;
    }
    match beichen_menu::equippable_slot_of(stack) {
        Some(equippable) => equippable == slot && !next_damage_will_break(stack),
        None => false,
    }
}

/// The stack a player has in vanilla `slot` (`LivingEntity.getItemBySlot`)
/// as a flat inventory index. `None` for the animal-only slots.
fn player_flat_slot(p: &Player, slot: EquipmentSlot) -> Option<usize> {
    Some(match slot {
        EquipmentSlot::MainHand => 36 + p.inventory.selected as usize,
        EquipmentSlot::OffHand => 45,
        // `InventoryMenu` SLOT_IDS: HEAD, CHEST, LEGS, FEET at flats 5..=8.
        EquipmentSlot::Head => 5,
        EquipmentSlot::Chest => 6,
        EquipmentSlot::Legs => 7,
        EquipmentSlot::Feet => 8,
        EquipmentSlot::Body | EquipmentSlot::Saddle => return None,
    })
}

fn living_slot_index(slot: EquipmentSlot) -> usize {
    match slot {
        EquipmentSlot::MainHand => beichen_player::entity::living::SLOT_MAINHAND,
        EquipmentSlot::OffHand => beichen_player::entity::living::SLOT_OFFHAND,
        EquipmentSlot::Feet => beichen_player::entity::living::SLOT_FEET,
        EquipmentSlot::Legs => beichen_player::entity::living::SLOT_LEGS,
        EquipmentSlot::Chest => beichen_player::entity::living::SLOT_CHEST,
        EquipmentSlot::Head => beichen_player::entity::living::SLOT_HEAD,
        EquipmentSlot::Body => beichen_player::entity::living::SLOT_BODY,
        EquipmentSlot::Saddle => beichen_player::entity::living::SLOT_SADDLE,
    }
}

/// The `EquipmentSlot`s of `player` that satisfy [`canGlide_using`], in
/// `EquipmentSlot.VALUES` order (`updateFallFlying`'s
/// `slotsWithGliders`).
fn player_glider_slots(p: &Player) -> Vec<EquipmentSlot> {
    let mut out = Vec::new();
    for slot in VALUES {
        let Some(flat) = player_flat_slot(p, slot) else { continue };
        if let Some(stack) = p.inventory.slots[flat].0.as_ref()
            && can_glide_using(stack, slot)
        {
            out.push(slot);
        }
    }
    out
}

fn mob_glider_slots(mob: &beichen_player::entity::living::MobData) -> Vec<EquipmentSlot> {
    let mut out = Vec::new();
    for slot in VALUES {
        let idx = living_slot_index(slot);
        if can_glide_using(&mob.living.equipment[idx], slot) {
            out.push(slot);
        }
    }
    out
}

/// `LivingEntity.isInWater()` for a player — fluid in the feet cells (the
/// same probe the mob path uses, `mobs::fluid_state`).
fn player_in_water(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(p) = server.players().players.get(&eid) else { return false };
    let world = &server.level(p.level).world;
    beichen_state::entity_util::fluid_state(world, p.pos, 0.6).0
}

/// `Entity.isInLiquid()` (`Entity`) = `isInWater() || isInLava()`.
/// Lava uses the player box (`Entity.isInLava`, `Entity`); the
/// `firstTick` gate is not modelled, since the start request never lands on a
/// player's first tick.
fn player_in_liquid(server: &beichen_state::ServerState, eid: i32) -> bool {
    if player_in_water(server, eid) {
        return true;
    }
    let Some(p) = server.players().players.get(&eid) else { return false };
    let world = &server.level(p.level).world;
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    // `EntityDimensions.PLAYER` = 0.6 x 1.8 from the feet.
    let aabb = mc_data::math::Aabb::new(
        p.pos.x - 0.3,
        p.pos.y,
        p.pos.z - 0.3,
        p.pos.x + 0.3,
        p.pos.y + 1.8,
        p.pos.z + 0.3,
    );
    mc_physics::is_in_lava(aabb, &getter)
}

/// `Player.canGlide()` (`Player`) +
/// `LivingEntity.canGlide()` (`LivingEntity`) for a player.
///
/// `!onGround && !isPassenger && !hasEffect(LEVITATION) && any glider`, with
/// the `Player` arm's `!abilities.flying` in front.
pub fn player_can_glide(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(p) = server.players().players.get(&eid) else { return false };
    if p.is_flying || p.on_ground || p.vehicle.is_some() {
        return false;
    }
    if p.effects.contains_key(&beichen_combat::health::effect_id("minecraft:levitation")) {
        return false;
    }
    !player_glider_slots(p).is_empty()
}

/// `LivingEntity.canGlide()` (`LivingEntity`) for a mob or
/// armor stand.
pub fn living_can_glide(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let mob = match &e.data {
        EntData::Mob(m) => m,
        // An `ArmorStand` is a `LivingEntity` with no equipment model in this
        // port, so it can never satisfy `canGlideUsing`.
        _ => return false,
    };
    let living = &mob.living;
    if e.on_ground || e.vehicle.is_some() {
        return false;
    }
    if living
        .effects
        .contains_key(&beichen_combat::health::effect_id("minecraft:levitation"))
    {
        return false;
    }
    !mob_glider_slots(mob).is_empty()
}

/// `Entity.setSharedFlag(7, value)` for a player: the wire flag plus the
/// derived pose (`Player.getDesiredPose`'s `isFallFlying` arm,
/// `Player`).
fn set_player_fall_flying(p: &mut Player, value: bool) {
    if value {
        p.shared_flag_bits |= shared_flags::FALL_FLYING;
        p.pose = pose::FALL_FLYING;
    } else {
        p.shared_flag_bits &= !shared_flags::FALL_FLYING;
        // `updatePlayerPose` (`Player`): with the flag gone the
        // desired pose falls through to STANDING/CROUCHING/SPIN_ATTACK.
        p.pose = if p.sleeping_pos.is_some() {
            pose::SLEEPING
        } else if p.auto_spin_attack_ticks > 0 {
            pose::SPIN_ATTACK
        } else if p.is_sneaking() && !p.is_flying {
            pose::CROUCHING
        } else {
            pose::STANDING
        };
    }
    p.meta_dirty = true;
}

/// `Entity.setSharedFlag(7, value)` for a store living entity.
fn set_living_fall_flying(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let fire_bit = server.entity_of(eid).map(|e| e.remaining_fire_ticks > 0).unwrap_or(false);
    let (inv, glo) = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some((
                m.living
                    .effects
                    .contains_key(&beichen_combat::health::effect_id("minecraft:invisibility")),
                m.living
                    .effects
                    .contains_key(&beichen_combat::health::effect_id("minecraft:glowing")),
            )),
            _ => None,
        })
        .unwrap_or((false, false));
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    mob.living.fall_flying = value;
    let mut flags = if fire_bit { shared_flags::ON_FIRE } else { 0 };
    if inv {
        flags |= shared_flags::INVISIBLE;
    }
    if glo {
        flags |= shared_flags::GLOWING;
    }
    if value {
        flags |= shared_flags::FALL_FLYING;
    }
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        0,
        mc_protocol::metadata::EntityDataValue::Byte(flags as i8),
    ));
    // `Player.getDesiredPose`'s fall-flying arm is player-only; a mob keeps
    // its own pose (vanilla has no `Pose.FALL_FLYING` for `LivingEntity`).
}

/// `Player.startFallFlying` (`Player`).
pub fn start_fall_flying(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        set_player_fall_flying(p, true);
    }
}

/// `LivingEntity.stopFallFlying` (`LivingEntity`): the flag is
/// set true then false, so a client that missed the start still sees a
/// change. Setting it twice is what vanilla does; the intermediate `true`
/// never leaves the server because metadata flushes at end of tick.
pub fn stop_fall_flying(server: &mut beichen_state::ServerState, eid: i32) {
    if server.players().players.contains_key(&eid) {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            set_player_fall_flying(p, true);
        }
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            set_player_fall_flying(p, false);
            p.fall_fly_ticks = 0;
        }
        return;
    }
    set_living_fall_flying(server, eid, true);
    set_living_fall_flying(server, eid, false);
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.fall_fly_ticks = 0;
    }
}

/// `Player.tryToStartFallFlying` (`Player`): the START_FALL_FLYING
/// gate. Returns `false` when vanilla would call `stopFallFlying` instead.
pub fn try_to_start_fall_flying(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let already = server
        .players().players
        .get(&eid)
        .map(|p| p.shared_flag_bits & shared_flags::FALL_FLYING != 0)
        .unwrap_or(true);
    if already {
        return false;
    }
    if !player_can_glide(server, eid) {
        return false;
    }
    if player_in_liquid(server, eid) {
        return false;
    }
    start_fall_flying(server, eid);
    true
}

/// `LivingEntity.updateFallFlying` (`LivingEntity`).
///
/// `checkFallDistanceAccumulation` runs first for every glider; then the
/// server arm stops the flight when `canGlide` fails, and every 10 ticks of
/// `fallFlyTicks + 1` emits `ELYTRA_GLIDE` — damaging one random gliding
/// stack by 1 durability on the even 20-tick beats only.
pub fn update_fall_flying(server: &mut beichen_state::ServerState, eid: i32) {
    // `this.checkFallDistanceAccumulation()` (`Entity`).
    let dy = server
        .players().players
        .get(&eid)
        .map(|p| p.delta.y)
        .or_else(|| server.entity_of(eid).map(|e| e.vel.y))
        .unwrap_or(0.0);
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.fall_distance = mc_rules::fall::check_fall_distance_accumulation(p.fall_distance, dy);
    } else if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.fall_distance =
            mc_rules::fall::check_fall_distance_accumulation(mob.living.fall_distance, dy);
    }
    let is_player = server.players().players.contains_key(&eid);
    let can_glide = if is_player {
        player_can_glide(server, eid)
    } else {
        match server.entity_of(eid) {
            Some(e) => match &e.data {
                EntData::Mob(mob) => {
                    !e.on_ground
                        && e.vehicle.is_none()
                        && !mob
                            .living
                            .effects
                            .contains_key(&beichen_combat::health::effect_id("minecraft:levitation"))
                        && !mob_glider_slots(mob).is_empty()
                }
                _ => false,
            },
            None => false,
        }
    };
    // `if (!this.canGlide()) { this.setSharedFlag(7, false); return; }`
    if !can_glide {
        if is_player {
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                set_player_fall_flying(p, false);
                p.fall_fly_ticks = 0;
            }
        } else {
            set_living_fall_flying(server, eid, false);
            if let Some(e) = server.entity_of_mut(eid)
                && let EntData::Mob(mob) = &mut e.data
            {
                mob.living.fall_fly_ticks = 0;
            }
        }
        return;
    }
    let fall_fly_ticks = if is_player {
        server.players().players.get(&eid).map(|p| p.fall_fly_ticks).unwrap_or(0)
    } else {
        match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(mob)) => mob.living.fall_fly_ticks,
            _ => 0,
        }
    };
    // `int checkFallFlyTicks = this.fallFlyTicks + 1;`
    let check = fall_fly_ticks + 1;
    if check % 10 != 0 {
        return;
    }
    let interval = check / 10;
    if interval % 2 == 0 {
        // `Util.getRandom(slotsWithGliders, this.random)`.
        let slots = if is_player {
            server.players().players.get(&eid).map(player_glider_slots).unwrap_or_default()
        } else {
            match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Mob(mob)) => mob_glider_slots(mob),
                _ => Vec::new(),
            }
        };
        if !slots.is_empty() {
            let idx = server
                .entity_random(eid)
                .map(|rng| rng.next_int(slots.len() as i32) as usize)
                .unwrap_or(0)
                .min(slots.len() - 1);
            hurt_glider(server, eid, is_player, slots[idx]);
        }
    }
    // `this.gameEvent(GameEvent.ELYTRA_GLIDE)` (`LivingEntity`).
    let (level, pos) = if is_player {
        match server.players().players.get(&eid) {
            Some(p) => (p.level, p.pos),
            None => return,
        }
    } else {
        match server.entity_of(eid) {
            Some(e) => (e.level, e.feet_pos()),
            None => return,
        }
    };
    server.level_ctx(level).game_event(
        beichen_world::game_event::GameEvent::ELYTRA_GLIDE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
}

/// `ItemStack.hurtAndBreak(1, owner, slot)` on one gliding stack — the
/// `updateFallFlying` cadence (`LivingEntity`).
fn hurt_glider(server: &mut beichen_state::ServerState, eid: i32, is_player: bool, slot: EquipmentSlot) {
    if is_player {
        let Some(flat) = server.players().players.get(&eid).and_then(|p| player_flat_slot(p, slot)) else {
            return;
        };
        let Some((max, comps, item_name)) = server.players().players.get(&eid).and_then(|p| {
            let s = p.inventory.slots[flat].0.as_ref()?;
            if !beichen_menu::is_damageable(s) {
                return None;
            }
            Some((
                beichen_menu::max_damage(s),
                beichen_combat::health::stack_components(&server.core().enchantments, s),
                s.item.name(),
            ))
        }) else {
            return;
        };
        if max <= 0 {
            return;
        }
        let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
        let mut rng = beichen_combat::health::McRand(server.game_rng());
        let n = mc_rules::enchant::process_durability_change(reg, &comps, 1, None, Some(item_name), &mut rng);
        if n == 0 {
            return;
        }
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        let Some(s) = p.inventory.slots[flat].0.as_mut() else { return };
        let dmg = beichen_menu::damage(s) + n;
        if dmg >= max {
            p.inventory.slots[flat] = mc_protocol::item::Slot(None);
            p.equipment_dirty = true;
            let event = match slot {
                EquipmentSlot::MainHand => mc_data::entity_event::MAINHAND_BREAK,
                EquipmentSlot::OffHand => mc_data::entity_event::OFFHAND_BREAK,
                EquipmentSlot::Head => 49,
                EquipmentSlot::Chest => 50,
                EquipmentSlot::Legs => 51,
                EquipmentSlot::Feet => 52,
                _ => return,
            };
            // `LivingEntity.onEquippedItemBroken` → `broadcastEntityEvent`
            // (`LivingEntity`).
            crate::entities::broadcast_entity_event(server, eid, event);
        } else {
            s.patch.set(mc_data::components::DAMAGE, DataComponent::Int(dmg));
            p.inventory.dirty.insert(flat);
            p.equipment_dirty = true;
        }
        return;
    }
    let idx = living_slot_index(slot);
    server.hurt_mob_equipment( eid, idx, 1);
    server.broadcast_mob_equipment( eid);
}

/// `LivingEntity.isFallFlying()` for a player — the shared flag, not the pose.
#[inline]
pub fn player_is_fall_flying(p: &Player) -> bool {
    p.shared_flag_bits & shared_flags::FALL_FLYING != 0
}

/// `LivingEntity.isFallFlying()` for a store entity.
pub fn living_is_fall_flying(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(mob)) if mob.living.fall_flying
    )
}

/// `LivingEntity.travelFallFlying` (`LivingEntity`) for a store
/// living entity: while gliding the whole `travel` body is replaced by the
/// glide formula plus one plain `Entity.move` — no gravity tail, no friction
/// drag, no fluid branch — and gliding into a wall costs
/// `handleFallFlyingCollisions` damage.
///
/// `onClimbable` (`LivingEntity`) returns false for the
/// `CAN_GLIDE_THROUGH` tag (vines) while gliding, so a glider over vines keeps
/// flying; over a ladder it drops to `travelInAir` and stops gliding.
///
/// Cost: one `mc_physics::collide` sweep per gliding mob per tick, no
/// allocation, no extra packet (the position sync is the existing one).
pub fn travel_fall_flying(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some((world, e)) = server.entity_and_world_mut(eid) else {
        return false;
    };
    let getter = beichen_player::entity::store::PhysicsWorld { world };
    let half = {
        let EntData::Mob(mob) = &e.data else { return false };
        let (w, h) = mob.dims();
        Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0)
    };
    let feet_pos = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
    // `this.getInBlockState()` → the state at `blockPosition()` = the feet.
    let in_block = mc_physics::BlockGetter::block_state(&getter, mc_data::math::BlockPos::new(
        feet_pos.x.floor() as i32,
        feet_pos.y.floor() as i32,
        feet_pos.z.floor() as i32,
    ));
    let gliding = matches!(&e.data, EntData::Mob(mob) if mob.living.fall_flying);
    if !gliding {
        return false;
    }
    // `this.isFallFlying() && state.is(BlockTags.CAN_GLIDE_THROUGH)` → the
    // climbable probe is false, so the glide branch below runs.
    let climbable = !in_block.is_in_tag("minecraft:can_glide_through")
        && (in_block.is_in_tag("minecraft:climbable")
            || matches!(&e.data, EntData::Mob(m) if beichen_state::entity_util::spider_on_climbable(m) == Some(true)));
    if climbable {
        // `travelInAir(input); stopFallFlying();` — the caller runs the plain
        // air pass afterwards, so only the stop is done here.
        set_living_fall_flying(server, eid, true);
        set_living_fall_flying(server, eid, false);
        if let Some(en) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut en.data
        {
            mob.living.fall_fly_ticks = 0;
        }
        return false;
    }
    // `Vec3 lastMovement = this.getDeltaMovement(); double lastSpeed = …`.
    let last_movement = e.vel;
    let last_speed = mc_physics::horizontal_distance(last_movement);
    // `float leanAngle = this.getXRot() * 0.017453292F` reads `this.getXRot()`
    // = `getViewXRot(1.0)` for a living entity.
    let (x_rot, y_rot) = (e.x_rot, e.y_rot);
    let look = beichen_state::entity_util::view_vector(x_rot, y_rot);
    // `getEffectiveGravity()` — slow-falling caps it at `0.01` only while the
    // delta is descending (`LivingEntity`).
    let base_gravity = match &e.data {
        EntData::Mob(mob) => mob.living.attributes.value_now("gravity"),
        _ => 0.08,
    };
    let slow_falling = match &e.data {
        EntData::Mob(mob) => mob
            .living
            .effects
            .contains_key(&beichen_combat::health::effect_id("minecraft:slow_falling")),
        _ => false,
    };
    let gravity = if last_movement.y <= 0.0 && slow_falling {
        base_gravity.min(0.01)
    } else {
        base_gravity
    };
    // `this.setDeltaMovement(this.updateFallFlyingMovement(lastMovement))`.
    e.vel = mc_physics::update_fall_flying_movement(last_movement, look, x_rot, gravity);
    // `this.move(MoverType.SELF, this.getDeltaMovement())`.
    let coll_delta = e.vel;
    let box_ = mc_data::math::Aabb::new(
        e.pos.x - half.x,
        e.pos.y - half.y,
        e.pos.z - half.z,
        e.pos.x + half.x,
        e.pos.y + half.y,
        e.pos.z + half.z,
    );
    let ctx = mc_physics::EntityCtx {
        entity_bottom: feet_pos.y,
        descending: coll_delta.y < 0.0,
        can_walk_on_powder_snow: false,
        fall_distance: 0.0,
        can_stand_on_lava: false,
    };
    // `move` uses `maxUpStep()`; a gliding mob still steps like its type.
    let step_height = match &e.data {
        EntData::Mob(mob) => mob.living.attributes.value_now("step_height") as f32,
        _ => 0.6,
    };
    let (movement, flags) = mc_physics::collide(
        box_,
        coll_delta,
        step_height,
        e.on_ground,
        &getter,
        &[],
        Some(ctx),
    );
    e.pos = Vec3::new(
        e.pos.x + movement.x,
        e.pos.y + movement.y,
        e.pos.z + movement.z,
    );
    e.on_ground = flags.on_ground;
    // `Entity.move`'s `blockSpeedFactor` tail (`Entity`).
    let sf = mc_physics::fluid::block_speed_factor(
        Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z),
        &getter,
    );
    if sf != 1.0 {
        e.vel = Vec3::new(e.vel.x * sf as f64, e.vel.y, e.vel.z * sf as f64);
    }
    let new_speed = mc_physics::horizontal_distance(e.vel);
    if flags.horizontal {
        // `handleFallFlyingCollisions` (`LivingEntity`).
        let dmg = mc_physics::fall_flying_collision_damage(last_speed, new_speed);
        if dmg > 0.0 {
            let source = beichen_combat::health::mk_simple_source("minecraft:fly_into_wall");
            server.hurt_mob( eid, &source, dmg, None);
        }
    }
    true
}
