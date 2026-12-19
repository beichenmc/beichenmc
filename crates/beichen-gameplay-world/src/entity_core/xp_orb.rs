#![allow(unused_imports, dead_code)]
use bytes::Bytes;
use beichen_world::LevelAccess as _;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_physics::AabbExt;
use mc_protocol::Encode;
use mc_protocol::item::{DataComponent, ItemStack, Slot, SoundEvent};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue, ParticleData, ParticleOptions};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::consumables;
use mc_rules::damage::{self, DamageSource};
use mc_rules::effects::MobEffectInstance;
use mc_rules::explosion;
use mc_rules::projectile::{BREEZE_WIND_CHARGE_RADIUS, WIND_CHARGE_RADIUS};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, EntityKind, NonPlayerEntity, PhysicsWorld, ProjectileWorld, ThrowableKind};
use beichen_player::entity::{EntityTracker, TrackedEntity};
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_state::ServerState;
use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use crate::level_ctx::LevelCtx;
use super::*;

// ---------------------------------------------------------------------------
// ExperienceOrb (ExperienceOrb)
// ---------------------------------------------------------------------------

/// `ExperienceOrb.tick` — physics ran already; here: `scanForEntities`
/// (nearest player within 8), attraction lerp, `playerTouch` pickup with
/// `ExperienceOrb.repairPlayerItems` (`ExperienceOrb`): pick one
/// random worn/held item with an enchantment carrying `repair_with_xp`
/// (`EnchantmentHelper.getRandomItemWith`, — the six equipment
/// slots, filtered to damaged stacks and to the slot the enchantment allows),
/// repair it by
/// `modifyDurabilityToRepairFromXp(amount)` (Mending's `2 * amount`,
/// `enchantment/mending.json`), and recurse with the leftover XP. Returns the
/// XP that is still unspent, which is what `playerTouch` grants.
pub(super) fn repair_player_items(server: &mut beichen_state::ServerState, pid: i32, amount: i32) -> i32 {
    let rng = server.game_rng();
    let Some(p) = server.players().players.get(&pid) else {
        return amount;
    };
    // `EquipmentSlot.VALUES` order (mainhand, offhand, feet, legs, chest, head) with the flat inventory slot each lives
    // in (`Player.getInventory()`: MAINHAND is the selected hotbar slot). An empty slot is never a candidate: left out.
    let main = 36 + p.inventory.selected as usize;
    let (flats, mut mend): (Vec<usize>, Vec<mc_rules::enchant::MendItem>) = [main, 45, 8, 7, 6, 5]
        .into_iter()
        .filter_map(|flat| {
            let s = p.inventory.slots[flat].0.as_ref()?;
            // `getRandomItemWith(..., ItemStack::isDamaged)` (`ExperienceOrb`): `isDamaged` needs
            // `isDamageableItem`, so an unbreakable stack is reported as not damageable (`max_damage` 0).
            let item = mc_rules::enchant::MendItem {
                components: beichen_combat::health::stack_components(&server.core().enchantments, s),
                damage: beichen_menu::damage(s),
                max_damage: if beichen_menu::is_damageable(s) { beichen_menu::max_damage(s) } else { 0 },
            };
            Some((flat, item))
        })
        .unzip();
    let before: Vec<i32> = mend.iter().map(|m| m.damage).collect();
    let mut draws = beichen_combat::health::McRand(rng);
    let remaining = mc_rules::enchant::repair_player_items(&server.core().enchantments, &mut mend, amount, &mut draws);
    for ((flat, item), old) in flats.into_iter().zip(&mend).zip(before) {
        if item.damage == old {
            continue;
        }
        if let Some(p) = server.players_mut().players.get_mut(&pid) {
            if let Some(s) = p.inventory.slots[flat].0.as_mut() {
                s.patch.set(mc_data::components::DAMAGE, mc_protocol::item::DataComponent::Int(item.damage));
            }
            p.inventory.dirty.insert(flat);
        }
    }
    remaining
}

/// `Entity.distanceToSqr(Entity)` (`Entity`).
pub(super) fn orb_player_distance_sqr(player_feet: Vec3, orb_feet: Vec3) -> f64 {
    let dx = player_feet.x - orb_feet.x;
    let dy = player_feet.y - orb_feet.y;
    let dz = player_feet.z - orb_feet.z;
    dx * dx + dy * dy + dz * dz
}

pub fn orb_follow_eye_height(p: &beichen_player::Player) -> f32 {
    let height = beichen_player::pose_eye_height(p.pose) as f32;
    // `LivingEntity.getDimensions` (`LivingEntity`)
    // and `EntityDimensions.scale` (`EntityDimensions`): sleeping and dying are fixed.
    if matches!(p.pose, beichen_player::pose::SLEEPING | beichen_player::pose::DYING) {
        height
    } else {
        height * p.attributes.value_of_now(&mc_rules::attributes::SCALE) as f32
    }
}

/// `ExperienceOrb.followNearbyPlayer` (`ExperienceOrb`):
/// keep following until the cached player spectates or moves past 8 blocks. Only a new selection
/// tests `isDeadOrDying`; a dead nearest player masks farther live ones.
pub(super) fn follow_nearby_orb_player(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) -> Option<Vec3> {
    let orb = server.entity_of(eid)?;
    let EntData::Orb { following_player, .. } = orb.data else { return None };
    let feet = orb.feet_pos();
    let spectator = beichen_player::GAMEMODE_SPECTATOR;
    // Java holds the old Player object across respawn (`PlayerList`) and keeps the
    // same object across teleport (`ServerPlayer`), without a level check here.
    // We hold a live eid: respawn reuses the slot, and we invalidate missing or cross-level
    // targets instead of retaining retired players or steering toward another level.
    let current = following_player.and_then(|id| server.players().players.get(&id)).filter(|p| {
        p.level == level && p.gamemode != spectator && !(orb_player_distance_sqr(p.pos, feet) > 64.0)
    });
    let (following, target) = if let Some(p) = current {
        (following_player, Some((p.pos, orb_follow_eye_height(p))))
    } else {
        // `EntityGetter.getNearestPlayer` (`EntityGetter`):
        // strictly under the radius, strictly closer to replace, feet-to-feet.
        let mut best_dist = 64.0;
        let mut best: Option<(i32, bool)> = None;
        crate::host::find_nearby_player(
            server, level, (feet.x - 8.0, feet.z - 8.0), (feet.x + 8.0, feet.z + 8.0),
            |p, level| {
                if p.gamemode != spectator {
                    let d = orb_player_distance_sqr(p.pos, feet);
                    if d < best_dist || (d == best_dist && best.is_some_and(|(id, _)| {
                        level.player_order.get_index_of(&p.eid) < level.player_order.get_index_of(&id)
                    })) {
                        best_dist = d;
                        best = Some((p.eid, p.dead || p.health <= 0.0));
                    }
                }
                None::<()>
            },
        );
        best.filter(|&(_, dead)| !dead).map_or((None, None), |(id, _)| {
            let p = &server.players().players[&id];
            (Some(id), Some((p.pos, orb_follow_eye_height(p))))
        })
    };
    if following != following_player
        && let EntData::Orb { following_player, .. } = &mut server.entity_of_mut(eid)?.data
    {
        *following_player = following;
    }
    let (pos, eye_height) = target?;
    let dir = Vec3::new(pos.x - feet.x, pos.y + f64::from(eye_height) / 2.0 - feet.y, pos.z - feet.z);
    let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
    let power = 1.0 - len / 8.0;
    let scale = power * power * 0.1;
    // `Vec3.normalize` (`Vec3`).
    if len < mc_physics::STEP_EPS {
        Some(Vec3::new(0.0 * scale, 0.0 * scale, 0.0 * scale))
    } else {
        Some(Vec3::new((dir.x / len) * scale, (dir.y / len) * scale, (dir.z / len) * scale))
    }
}

/// `ExperienceOrb.scanForMerges` (`ExperienceOrb`):
/// every 20 ticks (`tickCount % 20 == 1`, `ExperienceOrb`), the orb queries the
/// orbs of the level inside `getBoundingBox().inflate(ORB_MERGE_DISTANCE)` (0.5,
/// `ExperienceOrb`) and merges EVERY candidate `canMerge` accepts, in the order the
/// entity lookup returns them (`EntitySectionStorage.forEachAccessibleNonEmptySection`,
/// `EntitySectionStorage`: sections in x-ascending columns, within one column the
/// section-key order — z then y ascending, `SectionPos.asLong` — and inside a section the
/// insertion order of `ClassInstanceMultiMap`). Our lookup is the store's `nearby_entity_eids`
/// broad phase (32-block x/z cells, no y split): the cells it walks come back x-then-z and a
/// bucket is in store-insertion order, which models the vanilla order as far as the port's
/// section grid does. The merge outcome is commutative (`count += count`, `age = min`), so
/// the residual order difference is unobservable in gameplay.
///
/// Spigot `exp-merge-radius` (`SpigotWorldConfig`): `<= 0` (Paper default `-1`)
/// keeps the vanilla 0.5.
///
/// Runs at vanilla's point in the tick: after the (positionally neutral) water/lava velocity
/// adjustments and BEFORE `followNearbyPlayer` and the move, so the box it scans is the
/// tick's starting position. Called from `tick_entity` right before the orb step.
pub fn scan_orb_merges(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    scan_orb_merges_impl(server, eid, level)
}

/// [`scan_orb_merges`] exposed for the scan-cost harness (`orb_scan_cost.rs`), which
/// measures the broad-phase scan against the whole-level walk it replaced.
#[doc(hidden)]
pub fn scan_orb_merges_for_bench(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    scan_orb_merges_impl(server, eid, level)
}

pub(super) fn scan_orb_merges_impl(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    if server.level(level).entities.orb_eids().len() <= 1 {
        return;
    }
    let (mut value, mut count, pos) = {
        let Some(e) = server.entity_of(eid) else { return };
        match &e.data {
            EntData::Orb { value, count, .. } => (*value, *count, e.pos),
            _ => return,
        }
    };
    let merge_r = server.level_knobs(level).spigot.exp_merge_radius;
    let spigot_merge = merge_r > 0.0;
    let inflate_r = if spigot_merge { merge_r } else { 0.5 };
    let my_box = inflate_uniform(&entity_aabb(EntityKind::ExperienceOrb, pos), inflate_r);
    // The broad phase: only the entities in the cells the box overlaps, never the level.
    let mut candidates: Vec<i32> = Vec::new();
    server.level_mut(level).entities.nearby_entity_eids(my_box, &mut candidates);
    const MAX_SPIGOT_ORB_VALUE: i32 = i16::MAX as i32;
    let mut value_changed = false;
    for id in candidates {
        if id == eid {
            continue;
        }
        let (ovalue, oage, ocount, opos, oremoved) = match server.entity_of(id) {
            Some(e) => match &e.data {
                EntData::Orb { value, age, count, .. } => (*value, *age, *count, e.pos, e.removed),
                _ => continue,
            },
            None => continue,
        };
        if oremoved || !my_box.intersects(&entity_aabb(EntityKind::ExperienceOrb, opos)) {
            continue;
        }
        if spigot_merge {
            // Spigot/Paper `merge-radius.exp > 0`: clump nearby orbs regardless
            // of entity-id lane or denomination by folding total XP into `value`
            // (up to `i16::MAX`) and discarding the absorbed orb.
            let combined = (value as i64) * (count as i64) + (ovalue as i64) * (ocount as i64);
            if combined <= 0 || combined > MAX_SPIGOT_ORB_VALUE as i64 {
                continue;
            }
            mark_removed(server, id, beichen_player::entity::store::RemovalCause::Merge);
            let e = match server.entity_of_mut(eid) {
                Some(e) => e,
                None => return,
            };
            if let EntData::Orb { value: v, count: c, age: a, .. } = &mut e.data {
                *v = combined as i32;
                *c = 1;
                *a = (*a).min(oage);
                value = *v;
                count = *c;
                value_changed = true;
            } else {
                return;
            }
        } else {
            // Vanilla `canMerge` (`ExperienceOrb`): not removed, the
            // `(id - orbId) % 40 == 0` hash-lane, and the SAME `getValue()`.
            if ovalue != value || (id - eid).rem_euclid(40) != 0 {
                continue;
            }
            // `ExperienceOrb.merge` (`ExperienceOrb`): `count += orb.count`,
            // `age = min(age, orb.age)`, the absorbed orb is discarded. The value is NOT
            // added — DATA_VALUE stays put, so a merged orb pays out `value` once per count
            // on pickup. Every accepted candidate merges: vanilla's loop has no break.
            mark_removed(server, id, beichen_player::entity::store::RemovalCause::Merge);
            let e = match server.entity_of_mut(eid) {
                Some(e) => e,
                None => return,
            };
            if let EntData::Orb { count: c, age: a, .. } = &mut e.data {
                *c += ocount;
                *a = (*a).min(oage);
                count = *c;
            } else {
                return;
            }
        }
    }
    if value_changed && let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(8, EntityDataValue::Int(value)));
    }
}

/// `ExperienceOrb.tick`'s aging (`ExperienceOrb`):
/// the age increments after the move (the step runs above `tick_entity`'s dispatch) and the
/// orb despawns at 6000. Everything else of the orb tick — the merge scan, the follow, the
/// move — runs around the physics step; the PICKUP is player-side
/// (`Player.aiStep`, `Player`, in
/// `health::tick_player`), as is the `takeXpDelay` countdown (`Player`).
pub(super) fn tick_orb(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let _ = level;
    let mut age = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            EntData::Orb { age, .. } => *age,
            _ => return,
        }
    };
    age += 1;
    if age >= 6000 {
        mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Despawn);
        return;
    }
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        if let EntData::Orb { age: a, .. } = &mut e.data {
            *a = age;
        }
    }
}

/// `Player.aiStep`'s orb collection (`Player`):
/// of the orbs touching the pickup box, ONE random orb per tick is touched
/// (`Util.getRandom(orbs, this.random)`, `Player` — the player's own random;
/// our per-player stream stands in for the unported per-entity `RandomSource` exactly as it
/// does for the enchantment seed). The pickup box is the player's box inflated by
/// (1.0, 0.5, 1.0), or, for a passenger, the union of the player and vehicle boxes inflated
/// by (1.0, 0.0, 1.0) (`Player`). The box is pose- and scale-faithful:
/// `Avatar.POSES` (`Avatar`) with `EntityDimensions.scale` by the SCALE attribute
/// for the scalable poses (`EntityDimensions`); sleeping and dying are fixed —
/// a dead player never reaches this scan (the health gate), so only SLEEPING matters.
///
/// The broad phase is the store's `nearby_entity_eids` over the pickup box; the candidate
/// list's order is the store walk order. Vanilla iterates the section storage; either way the
/// CHOICE is uniform-random over the list (`Util.getRandom` draws `random.nextInt(orbs.size())`,
/// `Util`), so the order only permutes which index lands on which orb, which is
/// itself uniform. `random_range` is the uniform draw `RandomSource.nextInt(bound)` models.
pub fn orb_pickup_scan(server: &mut beichen_state::ServerState, pid: i32) {
    let (pos, pose, scale, level, vehicle) = {
        let Some(p) = server.players().players.get(&pid) else { return };
        if server.level(p.level).entities.orb_eids().is_empty() {
            return;
        }
        (
            p.pos,
            p.pose,
            p.attributes.value_of_now(&mc_rules::attributes::SCALE),
            p.level,
            p.vehicle,
        )
    };
    // `LivingEntity.getDimensions` (`LivingEntity`) for the player poses
    // (`Avatar`): (width, height), scaled unless the pose is fixed.
    let (w, h) = match pose {
        beichen_player::pose::SLEEPING | beichen_player::pose::DYING => (0.2_f64, 0.2_f64),
        beichen_player::pose::CROUCHING => (0.6 * scale, 1.5 * scale),
        beichen_player::pose::SWIMMING | beichen_player::pose::SPIN_ATTACK | beichen_player::pose::FALL_FLYING => {
            (0.6 * scale, 0.6 * scale)
        }
        _ => (0.6 * scale, 1.8 * scale),
    };
    let mut player_box = Aabb::new(
        pos.x - w / 2.0,
        pos.y,
        pos.z - w / 2.0,
        pos.x + w / 2.0,
        pos.y + h,
        pos.z + w / 2.0,
    );
    let mut inflate_y = 0.5;
    if let Some(vid) = vehicle {
        if let Some(v) = server.entity_of(vid).filter(|v| !v.removed) {
            let (vw, vh) = v.kind.dims();
            let vehicle_box = Aabb::new(
                v.pos.x - vw as f64 / 2.0,
                v.pos.y - vh as f64 / 2.0,
                v.pos.z - vw as f64 / 2.0,
                v.pos.x + vw as f64 / 2.0,
                v.pos.y + vh as f64 / 2.0,
                v.pos.z + vw as f64 / 2.0,
            );
            // `AABB.minmax` (`AABB`): the union box.
            player_box = Aabb::new(
                player_box.min_x.min(vehicle_box.min_x),
                player_box.min_y.min(vehicle_box.min_y),
                player_box.min_z.min(vehicle_box.min_z),
                player_box.max_x.max(vehicle_box.max_x),
                player_box.max_y.max(vehicle_box.max_y),
                player_box.max_z.max(vehicle_box.max_z),
            );
            inflate_y = 0.0;
        }
        // A removed vehicle: vanilla keeps the non-passenger branch's box.
    }
    let pickup = inflate(&player_box, 1.0, inflate_y, 1.0);
    let mut candidates: Vec<i32> = Vec::new();
    server.level_mut(level).entities.nearby_entity_eids(pickup, &mut candidates);
    let mut orbs: Vec<i32> = Vec::new();
    for id in candidates {
        let Some(e) = server.entity_of(id) else { continue };
        if e.removed || !matches!(e.data, EntData::Orb { .. }) {
            continue;
        }
        if entity_aabb(EntityKind::ExperienceOrb, e.pos).intersects(&pickup) {
            orbs.push(id);
        }
    }
    if orbs.is_empty() {
        return;
    }
    // `Util.getRandom(orbs, this.random)` (`Util`): one uniform draw of
    // `nextInt(orbs.size())` from the PLAYER's random.
    let chosen = {
        let Some(p) = server.players_mut().players.get_mut(&pid) else { return };
        use rand::Rng;
        let at = p.random.random_range(0..orbs.len());
        orbs[at]
    };
    orb_player_touch(server, pid, chosen);

}

/// `ExperienceOrb.playerTouch` (`ExperienceOrb`),
/// reached from the player side: `Player.aiStep` touches ONE random orb per tick.
/// `takeXpDelay` gates the touch; then `player.take(this, 1)`, mending repair, the XP
/// grant, and one unit off the orb's `count`.
pub fn orb_player_touch(server: &mut beichen_state::ServerState, pid: i32, eid: i32) {
    let delay = server.players().players.get(&pid).map(|p| p.xp_pickup_delay).unwrap_or(0);
    if delay != 0 {
        return;
    }
    let value_now = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Orb { value, .. }) => *value,
        _ => return,
    };
    if let Some(p) = server.players_mut().players.get_mut(&pid) {
        p.xp_pickup_delay = 2;
    }
    // `player.take(this, 1)` (`LivingEntity.take`, `LivingEntity`): `take_item_entity` to the
    // orb's trackers. The collector is one of them (it was sent the orb's spawn). Viewers that cannot see
    // a vanished collector are skipped inside the helper.
    // Before this, an XP pickup sent only `experience`; the oracle also sends `collect` to the picker.
    beichen_state::replay::FidelityState::xp(server, pid, eid, value_now);
    send_take_item_entity_to_trackers(server, eid, pid, 1);
    let remaining = repair_player_items(server, pid, value_now);
    if remaining > 0 {
        if let Some(p) = server.players_mut().players.get_mut(&pid) {
            beichen_combat::health::give_experience_points(p, remaining);
            p.sync_xp();
        }
    }
    // `ExperienceOrb.playerTouch` (`ExperienceOrb`) has no
    // server-side sound and draws nothing from the orb's random after
    // the XP: the pickup sound is the client's
    // (`ClientPacketListener.handleTakeItemEntity`), which is why the
    // orb's `getSoundSource()` is `AMBIENT`
    // (`ExperienceOrb`). Confirmed against the oracle
    // (packet_diff `soundsrc`).
    // `ExperienceOrb.playerTouch`: one orb leaves the
    // stack per pickup; only `count == 0` discards it.
    if let Some(e) = server.entity_of_mut(eid) {
        let left = match &mut e.data {
            EntData::Orb { count, .. } => {
                *count -= 1;
                *count
            }
            _ => 0,
        };
        if left <= 0 {
            mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Pickup);
        }
    }
}

/// `ExperienceOrb.award` (`ExperienceOrb`): spawn `value` xp at `pos`. The award is split into the vanilla
/// denominations and each piece is folded into a nearby orb of its value when one qualifies, else spawned as a new orb
/// (see [`award_orbs`]). Returns the last new orb's id, or -1 when every piece merged.
pub fn spawn_experience_orb(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, value: i32) -> i32 {
    let mut ctx = server.level_ctx(level);
    award_orbs(&mut ctx, pos, Vec3::default(), value)
}

/// `ExperienceOrb.awardWithDirection` (`ExperienceOrb`), used by `ThrownExperienceBottle.onHit`: the award
/// is pushed along `roughly` by each new orb's constructor.
pub fn award_experience_with_direction(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    roughly: Vec3,
    amount: i32,
) {
    let mut ctx = server.level_ctx(level);
    award_orbs(&mut ctx, pos, roughly, amount);
}

/// `ExperienceOrb.awardWithDirection` (`ExperienceOrb`): the award is split by
/// `ExperienceOrb.getExperienceValue` and each piece goes through `tryMergeToExisting`, else a new orb is constructed.
/// Returns the last new orb's id, or -1 when every piece merged.
pub(super) fn award_orbs(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: Vec3, roughly: Vec3, amount: i32) -> i32 {
    let mut remaining = amount;
    let mut last = -1;
    while remaining > 0 {
        let piece = mc_rules::experience::experience_value(remaining);
        remaining -= piece;
        if try_merge_existing_orb(ctx, pos, piece) {
            continue;
        }
        last = spawn_orb(ctx, pos, roughly, piece);
    }
    last
}

/// `ExperienceOrb.tryMergeToExisting` (`ExperienceOrb`):
/// - Under vanilla (`exp_merge_radius <= 0`): draw the level-random lane `nextInt(40)` and fold the
///   value into the first orb of the same value whose id is `0 (mod 40)` off it and whose box intersects
///   the 1×1×1 area at `pos` (`orb.count++`, `orb.age = 0`).
/// - Under Spigot/Paper (`exp_merge_radius > 0`): scan within `exp_merge_radius` via the broad-phase
///   spatial grid and fold the new XP into the first live orb whose combined XP fits within `i16::MAX`,
///   keeping all dropped XP concentrated in a single orb clump.
pub(super) fn try_merge_existing_orb(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: Vec3, value: i32) -> bool {
    let merge_r = ctx.knobs().spigot.exp_merge_radius;
    if merge_r > 0.0 {
        if ctx.level().entities.orb_eids().is_empty() {
            return false;
        }
        const MAX_SPIGOT_ORB_VALUE: i64 = i16::MAX as i64;
        let area = Aabb::new(
            pos.x - merge_r,
            pos.y - merge_r,
            pos.z - merge_r,
            pos.x + merge_r,
            pos.y + merge_r,
            pos.z + merge_r,
        );
        let mut candidates: Vec<i32> = Vec::new();
        ctx.level_mut().entities.nearby_entity_eids(area, &mut candidates);
        let target = {
            let entities = &ctx.level().entities;
            candidates.into_iter().find(|&orb_eid| {
                let Some(e) = entities.get(orb_eid) else { return false };
                if e.removed {
                    return false;
                }
                let EntData::Orb { value: orb_value, count, .. } = &e.data else {
                    return false;
                };
                let combined = (*orb_value as i64) * (*count as i64) + value as i64;
                combined > 0
                    && combined <= MAX_SPIGOT_ORB_VALUE
                    && entity_aabb(EntityKind::ExperienceOrb, e.pos).intersects(&area)
            })
        };
        let Some(orb_eid) = target else { return false };
        if let Some(e) = ctx.level_mut().entities.get_mut(orb_eid) {
            let new_val = if let EntData::Orb { value: orb_value, count, age, .. } = &mut e.data {
                let combined = ((*orb_value as i64) * (*count as i64) + value as i64) as i32;
                *orb_value = combined;
                *count = 1;
                *age = 0;
                Some(combined)
            } else {
                None
            };
            if let Some(v) = new_val {
                e.push_meta(EntityDataItem::new(8, EntityDataValue::Int(v)));
            }
        }
        return true;
    }
    let lane = ctx.world_ticks_mut().random.next_int_bound(40);
    let entities = &ctx.level().entities;
    let orb_eids = entities.orb_eids();
    if orb_eids.is_empty() {
        return false;
    }
    let area = Aabb::new(pos.x - 0.5, pos.y - 0.5, pos.z - 0.5, pos.x + 0.5, pos.y + 0.5, pos.z + 0.5);
    let target = orb_eids.iter().find_map(|&orb_eid| {
        let e = entities.get(orb_eid)?;
        if e.removed {
            return None;
        }
        let EntData::Orb { value: orb_value, .. } = &e.data else {
            return None;
        };
        // `canMerge` (`ExperienceOrb`): the id lane and the value.
        if *orb_value != value || (e.eid - lane).rem_euclid(40) != 0 {
            return None;
        }
        entity_aabb(EntityKind::ExperienceOrb, e.pos).intersects(&area).then_some(e.eid)
    });
    let Some(orb_eid) = target else { return false };
    if let Some(e) = ctx.level_mut().entities.get_mut(orb_eid) {
        if let EntData::Orb { count, age, .. } = &mut e.data {
            *count += 1;
            *age = 0;
        }
    }
    true
}

/// `new ExperienceOrb(level, pos, roughly, value)` (`ExperienceOrb`) for one award piece: the orb's own
/// `Entity.random` draws its yaw and the random movement vector, the vector is flipped when it points against `roughly`,
/// the box is pushed `size / 2` (`size` = `AABB.getSize()`, the 0.5³ orb box → 0.25) along `roughly`, and a box that lands
/// in a block is unstuck like vanilla.
pub(super) fn spawn_orb(ctx: &mut crate::level_ctx::LevelCtx<'_>, award: Vec3, roughly: Vec3, value: i32) -> i32 {
    let len_sqr = roughly.x * roughly.x + roughly.y * roughly.y + roughly.z * roughly.z;
    // `Vec3.normalize()`: zero below 1.0E-4 length.
    let dir = if len_sqr < 1.0e-4 {
        Vec3::ZERO
    } else {
        let len = len_sqr.sqrt();
        Vec3::new(roughly.x / len, roughly.y / len, roughly.z / len)
    };
    // `double size = this.getBoundingBox().getSize();`
    let size = entity_aabb(EntityKind::ExperienceOrb, award).size();
    let feet = Vec3::new(
        award.x + dir.x * size * 0.5,
        award.y + dir.y * size * 0.5,
        award.z + dir.z * size * 0.5,
    );
    // The store keeps bbox centres; vanilla's position is the feet point.
    let center = Vec3::new(feet.x, feet.y + 0.25, feet.z);
    let (eid, mut movement, yaw) = {
        let (level_ref, sim, next_eid, tracker) = ctx.spawn_ctx_parts();
        let eid = *next_eid;
        *next_eid += 1;
        let level = level_ref.id;
        let rng_base = level_ref.world_ticks.game_seed();
        spawn_entity_parts(
            &mut level_ref.entities,
            tracker,
            eid,
            level,
            EntData::Orb {
                value, age: 0, health: beichen_player::entity::store::ORB_DEFAULT_HEALTH, count: 1, following_player: None,
            },
            center,
            Vec3::default(),
            0.0,
            0.0,
            None,
            tracking_range_for_knobs(sim.knobs, "minecraft:experience_orb"),
            rng_base,
        );
        // `this.setYRot(this.random.nextFloat() * 360.0F)` and the movement draw (`ExperienceOrb`), from the orb's
        // own stream; the vector is flipped to point along `roughly` before it becomes the delta movement.
        let mut movement = Vec3::ZERO;
        let mut yaw = 0.0f32;
        if let Some(e) = level_ref.entities.get_mut(eid) {
            let r = &mut e.random;
            yaw = r.next_f32() * 360.0;
            movement = Vec3::new(
                (r.next_f64() * 0.2 - 0.1) * 2.0,
                r.next_f64() * 0.2 * 2.0,
                (r.next_f64() * 0.2 - 0.1) * 2.0,
            );
        }
        (eid, movement, yaw)
    };
    if len_sqr > 0.0 && roughly.x * movement.x + roughly.y * movement.y + roughly.z * movement.z < 0.0 {
        movement = Vec3::new(-movement.x, -movement.y, -movement.z);
    }
    // `if (!level.noCollision(this.getBoundingBox())) this.unstuckIfPossible(size);`
    let free = unstuck_orb_center(ctx.world(), center);
    if let Some(e) = ctx.level_mut().entities.get_mut(eid) {
        e.y_rot = yaw;
        e.vel = movement;
        if free != center {
            e.pos = free;
        }
    }
    eid
}

/// A single orb of exactly `value`, no split and no merge: the direct constructor `new ExperienceOrb(level, pos, ZERO,
/// value)` followed by `addFreshEntity` (fishing `FishingHook`, breeding `Animal`, villager and
/// wandering-trader trades `Villager`, `WanderingTrader`).
pub fn spawn_experience_orb_raw(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, value: i32) -> i32 {
    let mut ctx = server.level_ctx(level);
    spawn_orb(&mut ctx, pos, Vec3::default(), value)
}


/// `ExperienceOrb.unstuckIfPossible` (`ExperienceOrb`), run by every orb constructor whose box is inside a
/// block (`ExperienceOrb`): `Level.findFreePosition(this, AABB.ofSize(centre, size, size, size), centre, w,
/// h, w)` (`CollisionGetter`) moves the box centre to the closest free centre, and stays put when none is
/// free. `size` is the box's `AABB.getSize()` (the mean extent). The obstacles are the block shapes in the search area
/// `allowed.inflate(w, h, w)` (`CollisionGetter`), each inflated by half the box.
pub fn unstuck_orb_center(world: &beichen_world::World, center: Vec3) -> Vec3 {
    let body = entity_aabb(EntityKind::ExperienceOrb, center);
    if beichen_state::entity_util::no_collision_in_world(world, body) {
        return center;
    }
    let (w, h) = (body.max_x - body.min_x, body.max_y - body.min_y);
    let size = (w + h + w) / 3.0;
    // Vanilla inflates by the exact `getBbWidth()/getBbHeight()` halves, not
    // by subtracted extents: `0.5000000000000001 / 2` shifts the winning
    // free edge by 1 ulp (the two 3999-case explosion mismatches).
    let (dim_w, dim_h) = EntityKind::ExperienceOrb.dims();
    let (dim_w, dim_h) = (dim_w as f64, dim_h as f64);
    let allowed = Aabb::new(
        center.x - size / 2.0,
        center.y - size / 2.0,
        center.z - size / 2.0,
        center.x + size / 2.0,
        center.y + size / 2.0,
        center.z + size / 2.0,
    );
    let search = allowed.inflated(dim_w, dim_h, dim_w);
    let obstacles: Vec<Aabb> = beichen_state::entity_util::block_collision_boxes_in_world(world, search)
        .into_iter()
        .map(|b| b.inflated(dim_w / 2.0, dim_h / 2.0, dim_w / 2.0))
        .collect();
    mc_physics::free_space::closest_free_point(allowed, &obstacles, center).unwrap_or(center)
}

/// `ExperienceOrb.award` on a `LevelCtx` (`ExperienceOrb`). The block-XP path holds the split borrow, not
/// `&mut Server`; it awards exactly as [`spawn_experience_orb`] does.
pub fn spawn_experience_orb_ctx(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: Vec3, value: i32) -> i32 {
    award_orbs(ctx, pos, Vec3::default(), value)
}

