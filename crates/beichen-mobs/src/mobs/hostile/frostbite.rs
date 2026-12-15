//! Frostbite — `minecraft:frostbite` (26.4), the zombie variant that
//! throws ice balls.
//!
//! Behavior follows the public 26.4 specifications (the official 26.4
//! changelog and the Minecraft Wiki articles for Frostbite / Ice Ball /
//! Freezing):
//! - a zombie-family hostile (24 HP, 0.21 movement speed, zombie-class
//!   melee damage) that switches between ranged and melee by target
//!   distance and whether it holds an ice ball;
//! - ranged: throws ice balls at targets within 16 blocks while closing
//!   in; fire rate depends on difficulty (public specs: ~1.5 s on
//!   Normal, ~1.0 s on Hard — the interval pair below averages to those
//!   rates; Easy uses the Normal pair, see the omissions);
//! - melee hits apply the Freezing effect for 3 seconds (60 ticks);
//! - immune to Freezing itself (the `immune_to_freezing` entity tag
//!   covers the undead), does not sink in or take damage from powder
//!   snow, and does not crack brittle ice (no brittle-ice cracking is
//!   modelled for any entity yet, so this holds trivially);
//! - zombies and husks submerged in powder snow convert into
//!   frostbites (22 s total); frostbites submerged in water convert
//!   into zombies (the zombie drowning tracker, `zombie.rs`).
//!
//! Documented omissions:
//! - The Easy-difficulty throw interval: goal registration only carries
//!   the hard flag (the `mob_goals` dispatch), so Easy reuses the
//!   Normal interval pair instead of its slower public rate.
//! - Powder-snow walk-on-top and stuck-speed exemption need the
//!   physics context flag (`can_walk_on_powder_snow`) threaded through
//!   mob travel; not done here.

use mc_ai::goals::{
    HurtByTargetGoal, LookAtPlayerGoal, NearestAttackableTargetGoal, RandomLookAroundGoal,
    RangedAttackGoal, RangedKind, RemoveBlockGoal, TargetKind, ZombieAttackGoal,
};
use mc_ai::{EntityRef, Flag, Flags, Goal, GoalCtx, RandomStrollGoal};
use mc_data::item::Item;
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

use beichen_player::entity::living::{
    MobData, MobVariant, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS,
};
use beichen_player::entity::store::{EntData, PhysicsWorld, ThrowableKind};
use beichen_state::misc_state::SoundSource;

use crate::entities::{self, broadcast_sound};

/// Ranged mode range: frostbites throw ice balls at targets within
/// 16 blocks (public 26.4 specs).
pub const MAX_RANGED_ATTACK_DISTANCE: f64 = 16.0;
/// Melee hits apply Freezing for 3 seconds = 60 ticks.
pub const FREEZING_TICKS_ON_MELEE: i32 = 60;
/// Powder-snow conversion tracker ticks: 140 ticks of affliction, then
/// 300 ticks to convert (22 s submerged in total).
pub const FREEZING_AFFLICTION_TICKS: i32 = 140;
pub const FREEZING_CONVERSION_TICKS: i32 = 300;

/// Throw interval pair (min, max ticks) by difficulty. The averages
/// match the public fire rates (~1.5 s Normal, ~1.0 s Hard); Easy
/// reuses the Normal pair (see the module omissions).
pub fn ranged_interval(hard: bool) -> (i32, i32) {
    if hard { (15, 30) } else { (20, 40) }
}

/// The ranged/melee mode switch (`shouldDoRangedAttack`): no ranged
/// attack beyond 16 blocks; at or beyond the mode threshold
/// (distance² 25 entering ranged mode, 9 leaving it — the hysteresis
/// keeps the mode from flickering) always ranged; closer in, ranged
/// only when melee range is not reached and no path reaches the
/// target (so it keeps throwing at a target it cannot walk to).
pub fn should_do_ranged(
    dist_sqr: f64,
    is_ranged: bool,
    in_melee_range: bool,
    path_unreachable: bool,
) -> bool {
    if dist_sqr > MAX_RANGED_ATTACK_DISTANCE * MAX_RANGED_ATTACK_DISTANCE {
        return false;
    }
    let threshold = if is_ranged { 9.0 } else { 25.0 };
    if dist_sqr >= threshold {
        return true;
    }
    if in_melee_range {
        return false;
    }
    path_unreachable
}

/// `Frostbite` goal set: ranged ice-ball throws at priority 1 (only
/// while an ice ball is held), the zombie melee attack at 2, a random
/// stroll at 3, the turtle-egg stomp and look goals the zombie family
/// registers alongside, and the zombie-family target set (players,
/// villagers, wandering traders, iron golems, baby turtles) plus
/// retaliation with zombified-piglin alerts.
pub fn register_goals(mob: &mut MobData, hard: bool) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(1, Box::new(FrostbiteRangedGoal::new(hard)));
    goals.add_goal(2, Box::new(ZombieAttackGoal::new(1.0, false)));
    goals.add_goal(
        3,
        Box::new(RandomStrollGoal::new(
            1.0,
            RandomStrollGoal::DEFAULT_INTERVAL,
            true,
        )),
    );
    if let Some(egg) = mc_data::block::Block::from_name("minecraft:turtle_egg") {
        goals.add_goal(4, Box::new(RemoveBlockGoal::new(egg, 1.0, 3)));
    }
    goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
    goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));

    targets.add_goal(
        1,
        Box::new(
            HurtByTargetGoal::new(Vec::new())
                .set_alert_others(Some(type_id("minecraft:zombified_piglin"))),
        ),
    );
    targets.add_goal(
        2,
        Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
    );
    targets.add_goal(
        3,
        Box::new(
            NearestAttackableTargetGoal::new(
                TargetKind::TypeId(type_id("minecraft:villager")),
                false,
            )
            .with_zombie_villager_lag_gate(),
        ),
    );
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:wandering_trader")),
            false,
        )),
    );
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:iron_golem")),
            true,
        )),
    );
    targets.add_goal(
        5,
        Box::new(
            NearestAttackableTargetGoal::with_interval(
                TargetKind::TypeId(type_id("minecraft:turtle")),
                10,
                true,
                false,
            )
            .with_selector(baby_turtle_on_land),
        ),
    );
}

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// A baby turtle on land (`Turtle.BABY_ON_LAND_SELECTOR`).
fn baby_turtle_on_land(e: &EntityRef) -> bool {
    e.age < 0
}

/// The ranged goal: a `RangedAttackGoal` gated on actually holding an
/// ice ball and on the mode switch ([`should_do_ranged`]). The throw
/// itself rides the shared snowball action channel; the server-side
/// dispatch resolves the projectile by mob type (the frostbite throws
/// ice balls, `throw_ice_ball`).
struct FrostbiteRangedGoal {
    inner: RangedAttackGoal,
    is_ranged: bool,
}

impl FrostbiteRangedGoal {
    fn new(hard: bool) -> Self {
        let (min, max) = ranged_interval(hard);
        Self {
            inner: RangedAttackGoal::with_interval_range(
                RangedKind::Snowball,
                1.0,
                min,
                max,
                MAX_RANGED_ATTACK_DISTANCE as f32,
            ),
            is_ranged: false,
        }
    }

    fn holding_ice_ball(ctx: &GoalCtx<'_>) -> bool {
        ctx.mob.main_hand == Item::from_name("minecraft:ice_ball").unwrap_or(Item::AIR)
    }

    fn should_do_ranged(&self, ctx: &mut GoalCtx<'_>, target: &EntityRef) -> bool {
        let dist_sqr = ctx.mob.distance_to_sqr_ref(target);
        let threshold = if self.is_ranged { 9.0 } else { 25.0 };
        // The path probe only matters inside the threshold and out of
        // melee range; everywhere else the pure mode switch decides.
        let path_unreachable = dist_sqr < threshold
            && !ctx.mob.is_within_melee_attack_range(target)
            && match ctx.nav.create_path_to_entity(ctx.world, ctx.mob, target, 0) {
                Some(path) => path.target == target.block_pos() && !path.can_reach(),
                None => false,
            };
        should_do_ranged(
            dist_sqr,
            self.is_ranged,
            ctx.mob.is_within_melee_attack_range(target),
            path_unreachable,
        )
    }

    fn gate(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if !Self::holding_ice_ball(ctx) {
            return false;
        }
        let Some(target) = ctx.target() else {
            return false;
        };
        if !target.is_alive {
            return false;
        }
        self.should_do_ranged(ctx, &target)
    }
}

impl Goal for FrostbiteRangedGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.gate(ctx) && self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.gate(ctx) && self.inner.can_continue_to_use(ctx)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.start(ctx);
        ctx.set_aggressive(true);
        self.is_ranged = true;
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
        ctx.set_aggressive(false);
        self.is_ranged = false;
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.tick(ctx);
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// Throw an ice ball at `target` (`performRangedAttack`): the
/// projectile leaves at the thrower's eye height (0.1 below the eye)
/// with speed 1.6 toward the target's aim anchor, compensated for
/// gravity along the horizontal distance, and the throw sound plays
/// from the frostbite.
pub fn throw_ice_ball(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let (feet, eye_y, level) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        let EntData::Mob(mob) = &e.data else { return };
        let feet = e.feet_pos();
        (feet, feet.y + mob.eye_height() as f64, e.level)
    };
    let Some(t) = crate::mobs::resolve_entity_ref(server, target) else {
        return;
    };
    let xd = t.pos.x - feet.x;
    // Aim anchor: the target's eye height less snowball-style offset,
    // gravity-compensated over the horizontal distance.
    let yd = t.eye_y - 1.1;
    let zd = t.pos.z - feet.z;
    let yo = (xd * xd + zd * zd).sqrt() * 0.20000000298023224;
    let dir_y = yd + yo - (eye_y - 0.1);
    let stack = ItemStack {
        item: Item::from_name("minecraft:ice_ball").unwrap_or(Item::AIR),
        count: 1,
        patch: Default::default(),
    };
    // The store keeps the physics centre (the ice ball's half-height 0.125).
    let spawn = Vec3::new(feet.x, eye_y - 0.1 + 0.125, feet.z);
    let uncertainty = crate::mobs::ranged_attack_uncertainty(server, "minecraft:frostbite");
    entities::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let vel = crate::mobs::shoot_direction(xd, dir_y, zd, 1.6, uncertainty, rng);
        let (yaw, pitch) = crate::mobs::velocity_rotations(vel);
        (
            EntData::Throwable {
                kind: ThrowableKind::IceBall,
                owner: Some(eid),
                life: 0,
                stack,
                accel: 0.0,
            },
            vel,
            yaw,
            pitch,
        )
    });
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
    if !silent {
        let pitch = server
            .entity_random(eid)
            .map(|rng| 0.4 / (rng.next_f32() * 0.4 + 0.8))
            .unwrap_or(0.5);
        broadcast_sound(
            server,
            level,
            "minecraft:entity.frostbite.throw",
            feet,
            SoundSource::Hostile,
            1.0,
            pitch,
        );
    }
}

/// Whether `target` can accumulate freezing at all: not in the
/// freeze-immune entity types (the undead included), not on fire, and
/// — for players — not a spectator and not wearing freeze-immune
/// wearables (leather armor).
fn can_freeze_target(server: &beichen_state::ServerState, target: i32) -> bool {
    if let Some(p) = server.players().players.get(&target) {
        if p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.fire_ticks > 0 {
            return false;
        }
        for slot in 0..4 {
            if let Some(stack) = p.inventory.armor(slot).0.as_ref()
                && mc_data::tags::item_contains("minecraft:freeze_immune_wearables", stack.item.0)
            {
                return false;
            }
        }
        return beichen_state::entity_util::entity_can_freeze("minecraft:player");
    }
    let Some(e) = server.entity_of(target) else {
        return false;
    };
    if e.remaining_fire_ticks > 0 {
        return false;
    }
    beichen_state::entity_util::entity_can_freeze(e.kind.type_name())
}

/// `Frostbite.doHurtTarget`: a landed melee hit applies Freezing for
/// 3 seconds to a living target that can freeze.
pub fn on_melee_hit_freezing(server: &mut beichen_state::ServerState, target: i32) {
    if !can_freeze_target(server, target) {
        return;
    }
    let freezing = &mc_rules::effects::MOB_EFFECTS[mc_rules::effects::FREEZING as usize];
    let instance = mc_rules::effects::MobEffectInstance::new(freezing, FREEZING_TICKS_ON_MELEE);
    if server.players().players.contains_key(&target) {
        beichen_combat::health::apply_effect(server, target, instance);
    } else {
        crate::mobs::apply_effect_mob(server, target, instance);
    }
}

// ---------------------------------------------------------------------------
// Powder-snow conversion: zombie/husk submerged in powder snow become
// frostbites (140 ticks of affliction, then 300 ticks to convert).
// The tracker shares the plain affliction/conversion counters with the
// zombie drowning tracker; the two afflictions (eye in water vs. in
// powder snow) cannot run at once, and `zombie::drowning_tick` skips
// its reset while the zombie is in powder snow so the counters are
// not fought over — and this tick likewise skips its reset while the
// zombie's eye is in water, or it would starve the drowning tracker
// (whose progress it cannot tell apart from its own on the shared
// counters) and no submerged zombie/husk would ever convert.
// ---------------------------------------------------------------------------

/// The conversion tracker tick for a zombie or husk standing in
/// powder snow. Leather armor prevents the conversion.
pub fn freezing_conversion_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (in_powder_snow, eye_in_water, alive, no_ai) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        let EntData::Mob(mob) = &e.data else { return };
        if !matches!(
            mob.variant,
            MobVariant::Zombie { .. } | MobVariant::Husk { .. }
        ) {
            return;
        }
        let wearing_leather = [SLOT_FEET, SLOT_LEGS, SLOT_CHEST, SLOT_HEAD]
            .iter()
            .any(|&slot| {
                mob.living.equipment[slot]
                    .item
                    .name()
                    .starts_with("minecraft:leather_")
            });
        // `Zombie.drowningTracker`'s affliction test (`isEyeInFluid`
        // water) — mirrored here so this tracker can defer to it: the
        // shared counters carry no owner tag.
        let (w, h) = mob.dims();
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
        let eye = Vec3::new(feet.x, feet.y + mob.eye_height() as f64, feet.z);
        let world = &server.level(e.level).world;
        let aabb = mc_data::math::Aabb::new(
            feet.x - w as f64 / 2.0,
            feet.y,
            feet.z - w as f64 / 2.0,
            feet.x + w as f64 / 2.0,
            feet.y + h as f64,
            feet.z + w as f64 / 2.0,
        );
        let eye_in_water = mc_physics::eye_in_fluid(
            aabb,
            eye,
            &PhysicsWorld { world },
            Some(mc_physics::FluidKind::Water),
        );
        (
            e.is_in_powder_snow && !wearing_leather,
            eye_in_water,
            !mob.living.is_dead_or_dying(),
            mob.no_ai,
        )
    };
    if !alive || no_ai {
        return;
    }
    if !in_powder_snow && eye_in_water {
        // Submerged in water: the drowning tracker owns the shared
        // affliction/conversion counters this tick; resetting them
        // here would starve the husk/zombie -> zombie/drowned
        // conversion (the mirror of `zombie::drowning_tick`'s
        // powder-snow skip).
        return;
    }
    let converting = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(m) if m.converting))
        .unwrap_or(false);
    if !in_powder_snow {
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.affliction_time = -1;
            mob.converting = false;
            mob.conversion_time = -1;
        }
        if converting {
            set_freeze_converting(server, eid, false);
        }
        return;
    }
    if converting {
        let left = {
            let Some(e) = server.entity_of_mut(eid) else {
                return;
            };
            let EntData::Mob(mob) = &mut e.data else {
                return;
            };
            mob.conversion_time -= 1;
            mob.conversion_time
        };
        if left < 0 {
            finish_freezing_conversion(server, eid);
        }
        return;
    }
    let started = {
        let Some(e) = server.entity_of_mut(eid) else {
            return;
        };
        let EntData::Mob(mob) = &mut e.data else {
            return;
        };
        mob.affliction_time = mob.affliction_time.saturating_add(1).max(0);
        if mob.affliction_time >= FREEZING_AFFLICTION_TICKS {
            mob.converting = true;
            mob.conversion_time = FREEZING_CONVERSION_TICKS;
            true
        } else {
            false
        }
    };
    if started {
        set_freeze_converting(server, eid, true);
    }
}

/// The synched frostbite-conversion flag (metadata 19 on the zombie
/// family's synched data).
fn set_freeze_converting(server: &mut beichen_state::ServerState, eid: i32, converting: bool) {
    use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(
            19,
            EntityDataValue::Boolean(converting),
        ));
    }
}

/// Convert to a frostbite, then the conversion sound when not silent.
fn finish_freezing_conversion(server: &mut beichen_state::ServerState, eid: i32) {
    let pos = server.entity_of(eid).map(|e| e.feet_pos());
    let level = server.entity_level(eid);
    crate::mobs::convert_mob(server, eid, "minecraft:frostbite", true, true, 0);
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(true);
    if !silent && let Some(pos) = pos {
        broadcast_sound(
            server,
            level,
            "minecraft:entity.zombie.converted_to_frostbite",
            pos,
            SoundSource::Hostile,
            1.0,
            1.0,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_player::entity::living::MobData;

    #[test]
    fn frostbite_spawn_attributes_match_public_specs() {
        let mut mob = MobData::new("minecraft:frostbite").expect("frostbite has a living model");
        assert_eq!(mob.type_name(), "minecraft:frostbite");
        assert!(matches!(mob.variant, MobVariant::Frostbite { baby: false }));
        assert_eq!(mob.dims(), (0.6, 1.95));
        let attrs = &mut mob.living.attributes;
        assert_eq!(attrs.value("max_health"), 24.0);
        assert_eq!(attrs.value("movement_speed"), 0.20999999344348907);
        assert_eq!(attrs.value("attack_damage"), 3.0);
        assert_eq!(attrs.value("armor"), 2.0);
        assert_eq!(attrs.value("follow_range"), 35.0);
    }

    #[test]
    fn throw_intervals_average_to_the_public_fire_rates() {
        // Normal ~1.5 s, Hard ~1.0 s between throws.
        assert_eq!(ranged_interval(false), (20, 40));
        assert_eq!(ranged_interval(true), (15, 30));
    }

    #[test]
    fn ranged_melee_switch_has_hysteresis() {
        // Beyond 16 blocks: never ranged.
        assert!(!should_do_ranged(300.0, false, false, false));
        assert!(!should_do_ranged(300.0, true, false, true));
        // Mid-range, entering ranged mode (threshold 25): ranged.
        assert!(should_do_ranged(100.0, false, false, false));
        // Just inside the entry threshold, reachable path: melee closes in.
        assert!(!should_do_ranged(16.0, false, false, false));
        // Inside melee range: melee, even if the path is unreachable.
        assert!(!should_do_ranged(16.0, false, true, true));
        // Close but unreachable by path: keep throwing.
        assert!(should_do_ranged(16.0, false, false, true));
        // Already ranged: stays ranged down to distance² 9...
        assert!(should_do_ranged(16.0, true, false, false));
        // ...and only the unreachable/too-close cases drop it.
        assert!(!should_do_ranged(4.0, true, false, false));
        assert!(should_do_ranged(4.0, true, false, true));
    }

    #[test]
    fn goal_registration_accepts_a_frostbite() {
        let mut mob = MobData::new("minecraft:frostbite").expect("frostbite model");
        register_goals(&mut mob, false);
        register_goals(&mut mob, true);
    }
}
