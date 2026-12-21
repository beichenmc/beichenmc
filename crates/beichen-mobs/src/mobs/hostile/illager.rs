//! Illager family — vindicator, pillager, evoker, illusioner, vex and the
//! evoker's fangs (`illager*`,
//! `monster/Vex`, `projectile/EvokerFangs`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. `register_goals`
//! ports each type's `registerGoals`; `custom_server_ai_step` holds
//! `SpellcasterIllager.customServerAiStep`; the vex halves live in
//! `vex_move_control`/`travel_vex`/`post_travel_vex`; `tick_fangs` is the
//! `EvokerFangs.tick` state machine for the `EntData::EvokerFangs` entry.
//!
//! Documented omissions:
//! - `Raider.getTeam`-based halves of the shout/ally selectors (teams are not
//!   modelled).
//! - Pillager's 5-slot inventory (`InventoryCarrier`).
//! - `populateDefaultEquipmentEnchantments` (the enchantment providers are not
//!   modelled for spawn equipment; raids, which use `applyRaidBuffs`, are out
//!   of scope).
//! - `Evoker.considersEntityAsAlly`'s vex-owner branch and the scoreboard-team
//!   halves of `Raider` (teams are not modelled).
//! - `Vex.getOwner` persistence: the owner is saved as its UUID (`Vex`)
//!   and resolved back to a live entity id by [`resolve_vex_owner`] each tick.

use mc_ai::goal::GoalSelector;
use mc_ai::goals::{
    AvoidEntityGoal, FloatGoal, HoldGroundAttackGoal, HurtByTargetGoal, JohnnyAttackGoal,
    LongDistancePatrolGoal, LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal,
    ObtainRaidLeaderBannerGoal, PathfindToRaidGoal, RaiderOpenDoorGoal, RangedBowAttackGoal,
    RangedCrossbowAttackGoal, RaiderCelebration, RaiderMoveThroughVillageGoal, RandomStrollGoal,
    Spell, SpellcasterCastingSpellGoal, SpellcasterUseSpellGoal, TargetKind,
    VexChargeAttackGoal, VexCopyOwnerTargetGoal, VexRandomMoveGoal, VindicatorBreakDoorGoal,
};
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use crate::entities::{self, broadcast_sound};
use beichen_state::misc_state::SoundSource;

/// `minecraft:entity_type` id for the Raider-family ignore lists.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// The `Raider.class` family ids — the `HurtByTargetGoal(this, Raider.class)`
/// ignore list and the raider-shout target filter (`Raider`).
/// `Raider.class`'s `isAssignableFrom` covers every subclass, ravager
/// included (`Ravager`), which is the `#minecraft:raiders` tag.
pub fn raider_type_ids() -> Vec<u16> {
    RAIDERS
        .iter()
        .map(|name| type_id(name))
        .collect()
}

/// `#minecraft:raiders` (`data/minecraft/tags/entity_type/raiders.json`).
const RAIDERS: [&str; 6] = [
    "minecraft:evoker",
    "minecraft:pillager",
    "minecraft:ravager",
    "minecraft:vindicator",
    "minecraft:illusioner",
    "minecraft:witch",
];

fn is_raider_type(name: &str) -> bool {
    mc_ai::goals::is_raider_type(name)
}

/// `Raider.registerGoals` (`Raider`) — the raid goals every raider
/// subclass inherits through `super.registerGoals()`. `Ravager` and `Witch`
/// call this from their own `register_goals`.
pub fn add_raider_goals(goals: &mut GoalSelector) {
    goals.add_goal(1, Box::new(ObtainRaidLeaderBannerGoal::new()));
    goals.add_goal(3, Box::new(PathfindToRaidGoal::new()));
    goals.add_goal(
        4,
        Box::new(RaiderMoveThroughVillageGoal::new(1.0499999523162842, 1)),
    );
    goals.add_goal(5, Box::new(RaiderCelebration::new()));
}

/// `Vindicator.registerGoals` (`Vindicator`).
fn register_vindicator(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    add_raider_goals(goals);
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(
        1,
        Box::new(AvoidEntityGoal::new(type_id("minecraft:creaking"), 8.0, 1.0, 1.2)),
    );
    // 2/3: the raid door goals (`Vindicator`). Both gate on
    // `Raider.hasActiveRaid`, which is why the vindicator opens — and on
    // NORMAL/HARD breaks — a door only inside an active raid.
    goals.add_goal(2, Box::new(VindicatorBreakDoorGoal::new()));
    goals.add_goal(3, Box::new(RaiderOpenDoorGoal::new()));
    goals.add_goal(4, Box::new(HoldGroundAttackGoal::new(10.0)));
    goals.add_goal(5, Box::new(MeleeAttackGoal::new(1.0, false)));
    // `PatrollingMonster.registerGoals` priority 4 (`PatrollingMonster`).
    goals.add_goal(4, Box::new(LongDistancePatrolGoal::new(0.7, 0.595)));
    targets.add_goal(
        1,
        Box::new(HurtByTargetGoal::new(raider_type_ids()).set_alert_others(None)),
    );
    targets.add_goal(2, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:villager")),
            true,
        )),
    );
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:iron_golem")),
            true,
        )),
    );
    // `new VindicatorJohnnyAttackGoal(this)` (`Vindicator`).
    targets.add_goal(4, Box::new(JohnnyAttackGoal::new()));
    goals.add_goal(8, Box::new(RandomStrollGoal::new(0.6, 120, true)));
    goals.add_goal(9, Box::new(LookAtPlayerGoal::new(3.0)));
    goals.add_goal(10, Box::new(LookAtPlayerGoal::new(8.0)));
}

/// `Pillager.registerGoals` (`Pillager`).
fn register_pillager(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    add_raider_goals(goals);
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(
        1,
        Box::new(AvoidEntityGoal::new(type_id("minecraft:creaking"), 8.0, 1.0, 1.2)),
    );
    goals.add_goal(2, Box::new(HoldGroundAttackGoal::new(10.0)));
    goals.add_goal(3, Box::new(RangedCrossbowAttackGoal::new(1.0, 8.0)));
    goals.add_goal(4, Box::new(LongDistancePatrolGoal::new(0.7, 0.595)));
    goals.add_goal(8, Box::new(RandomStrollGoal::new(0.6, 120, true)));
    goals.add_goal(9, Box::new(LookAtPlayerGoal::new(15.0)));
    goals.add_goal(10, Box::new(LookAtPlayerGoal::new(15.0)));
    targets.add_goal(
        1,
        Box::new(HurtByTargetGoal::new(raider_type_ids()).set_alert_others(None)),
    );
    targets.add_goal(2, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:villager")),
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
}

/// `Evoker.registerGoals` (`Evoker`).
fn register_evoker(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    add_raider_goals(goals);
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(1, Box::new(SpellcasterCastingSpellGoal::new()));
    goals.add_goal(
        2,
        Box::new(AvoidEntityGoal::new(type_id("minecraft:player"), 8.0, 0.6, 1.0)),
    );
    goals.add_goal(
        3,
        Box::new(AvoidEntityGoal::new(type_id("minecraft:creaking"), 8.0, 0.6, 1.0)),
    );
    goals.add_goal(4, Box::new(SpellcasterUseSpellGoal::new(Spell::SummonVex)));
    goals.add_goal(5, Box::new(SpellcasterUseSpellGoal::new(Spell::Fangs)));
    goals.add_goal(6, Box::new(SpellcasterUseSpellGoal::new(Spell::Wololo)));
    goals.add_goal(8, Box::new(RandomStrollGoal::new(0.6, 120, true)));
    goals.add_goal(9, Box::new(LookAtPlayerGoal::new(3.0)));
    goals.add_goal(10, Box::new(LookAtPlayerGoal::new(8.0)));
    targets.add_goal(
        1,
        Box::new(HurtByTargetGoal::new(raider_type_ids()).set_alert_others(None)),
    );
    targets.add_goal(2, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:villager")),
            false,
        )),
    );
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:iron_golem")),
            false,
        )),
    );
}

/// `Illusioner.registerGoals` (`Illusioner`).
fn register_illusioner(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(1, Box::new(SpellcasterCastingSpellGoal::new()));
    goals.add_goal(
        3,
        Box::new(AvoidEntityGoal::new(type_id("minecraft:creaking"), 8.0, 1.0, 1.2)),
    );
    goals.add_goal(4, Box::new(SpellcasterUseSpellGoal::new(Spell::Disappear)));
    goals.add_goal(5, Box::new(SpellcasterUseSpellGoal::new(Spell::Blindness)));
    goals.add_goal(6, Box::new(RangedBowAttackGoal::new(0.5, 20, 15.0)));
    goals.add_goal(8, Box::new(RandomStrollGoal::new(0.6, 120, true)));
    goals.add_goal(9, Box::new(LookAtPlayerGoal::new(3.0)));
    goals.add_goal(10, Box::new(LookAtPlayerGoal::new(8.0)));
    targets.add_goal(
        1,
        Box::new(HurtByTargetGoal::new(raider_type_ids()).set_alert_others(None)),
    );
    targets.add_goal(2, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:villager")),
            false,
        )),
    );
    targets.add_goal(
        3,
        Box::new(NearestAttackableTargetGoal::new(
            TargetKind::TypeId(type_id("minecraft:iron_golem")),
            false,
        )),
    );
}

/// `Vex.registerGoals` (`Vex`).
fn register_vex(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(4, Box::new(VexChargeAttackGoal::new()));
    goals.add_goal(8, Box::new(VexRandomMoveGoal::new()));
    goals.add_goal(9, Box::new(LookAtPlayerGoal::new(3.0)));
    goals.add_goal(10, Box::new(LookAtPlayerGoal::new(8.0)));
    targets.add_goal(
        1,
        Box::new(HurtByTargetGoal::new(raider_type_ids()).set_alert_others(None)),
    );
    targets.add_goal(2, Box::new(VexCopyOwnerTargetGoal::new()));
    targets.add_goal(3, Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)));
}

/// `registerGoals` for the illager family + the vex.
pub fn register_goals(mob: &mut MobData) {
    match mob.type_name() {
        "minecraft:vindicator" => register_vindicator(mob),
        "minecraft:pillager" => register_pillager(mob),
        "minecraft:evoker" => register_evoker(mob),
        "minecraft:illusioner" => register_illusioner(mob),
        "minecraft:vex" => register_vex(mob),
        _ => {}
    }
}

/// `SpellcasterIllager.customServerAiStep` (`SpellcasterIllager`):
/// `if (spellCastingTickCount > 0) spellCastingTickCount--`.
///
/// The goal writes the count during the selector pass; the decrement runs
/// after it (vanilla order), so the countdown starts the tick a spell begins.
pub fn custom_server_ai_step(mob: &mut MobData) {
    if let MobVariant::Evoker { spell_casting_tick_count, .. }
    | MobVariant::Illusioner { spell_casting_tick_count, .. } = &mut mob.variant
    {
        if *spell_casting_tick_count > 0 {
            *spell_casting_tick_count -= 1;
        }
    }
}

/// `Vindicator.customServerAiStep` (`Vindicator`):
///
/// ```java
/// if (!this.isNoAi() && GoalUtils.hasGroundPathNavigation(this)) {
///    boolean canOpenDoors = level.isRaided(this.blockPosition());
///    this.getNavigation().setCanOpenDoors(canOpenDoors);
/// }
/// ```
///
/// Runs after the goal/navigation pass (`Mob.serverAiStep`, `Mob`
/// ticks `navigation` before `customServerAiStep`), so the flag a vindicator
/// pathfinds with is the previous tick's answer — the vanilla latency.
pub fn can_open_doors_step(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    let Some(pos) = server.entity_of(eid).map(|e| {
        mc_data::math::BlockPos::new(
            e.pos.x.floor() as i32,
            e.pos.y.floor() as i32,
            e.pos.z.floor() as i32,
        )
    }) else {
        return;
    };
    // `Raids` is the only producer of `ServerLevel.isRaided`; without the
    // feature no raid exists and `raids.dat` is never read.
    let can_open_doors = server
        .core().features
        .contains(beichen_state::features::Feature::Raids)
        && crate::raids::is_raided(server, level, pos);
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.ai.navigation.set_can_open_doors(can_open_doors);
    }
}

/// `Raider.finalizeSpawn`'s equipment + `PatrollingMonster.finalizeSpawn`'s
/// banner/patrol state (`Vindicator`, `Pillager`,
/// `Illusioner`, `PatrollingMonster`).
///
/// `leader_roll` is the already-drawn `random.nextFloat() < 0.06F` result
/// (the spawn-reason gates live in the caller: a patrol spawn always sets
/// `patrolling`, and `finalize_spawn` has no spawn-reason parameter).
pub fn finalize_spawn(mob: &mut MobData, leader_roll: bool) {
    // `populateDefaultEquipmentSlots`: the vindicator's axe is set by the spawn arm (not in a raid,
    // `Vindicator`); a raid raider skips it because it is in a raid when finalized.
    let main_hand = match mob.type_name() {
        "minecraft:pillager" => Some("minecraft:crossbow"),
        // `Illusioner.finalizeSpawn` sets a bow before `super.finalizeSpawn`
        // (`Illusioner`).
        "minecraft:illusioner" => Some("minecraft:bow"),
        _ => None,
    };
    if let Some(name) = main_hand {
        if let Some(item) = mc_data::item::Item::from_name(name) {
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = ItemStack {
                item,
                count: 1,
                patch: Default::default(),
            };
        }
    }
    // `Vex.populateDefaultEquipmentSlots` (`Vex`): iron sword,
    // drop chance 0.
    if mob.type_name() == "minecraft:vex" {
        if let Some(item) = mc_data::item::Item::from_name("minecraft:iron_sword") {
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = ItemStack {
                item,
                count: 1,
                patch: Default::default(),
            };
            mob.living.drop_chances[beichen_player::entity::living::SLOT_MAINHAND] = 0.0;
        }
        return;
    }
    if mob.type_name() == "minecraft:vindicator" {
        // `Vindicator.finalizeSpawn` (`Vindicator`):
        // `this.getNavigation().setCanOpenDoors(true)` — every spawned
        // vindicator can path through a closed wooden door;
        // `Vindicator.customServerAiStep` then re-derives the flag
        // from `level.isRaided(pos)` each tick (see [`can_open_doors_step`]).
        mob.ai.navigation.set_can_open_doors(true);
    }
    let raider = match &mut mob.variant {
        MobVariant::Vindicator { raider, .. }
        | MobVariant::Pillager { raider, .. }
        | MobVariant::Evoker { raider, .. }
        | MobVariant::Illusioner { raider, .. }
        | MobVariant::Ravager { raider, .. } => Some(raider),
        _ => None,
    };
    let Some(raider) = raider else { return };
    // `Raider.finalizeSpawn` (`Raider`):
    // `setCanJoinRaid(!is(WITCH) || spawnReason != NATURAL)`. Every type that
    // reaches this function is a non-witch raider, so the flag is true for
    // every spawn reason (natural pillager patrols included). The witch and
    // the raid's own `EVENT` spawns are set by `gameplay::raids`.
    raider.can_join_raid = true;
    if leader_roll {
        raider.patrol_leader = true;
    }
    if raider.patrol_leader {
        // `Raid.getOminousBannerInstance` + the 2.0 head drop chance.
        if let Some(banner) = crate::raids::ominous_banner_item() {
            mob.living.equipment[beichen_player::entity::living::SLOT_HEAD] = banner;
            mob.living.drop_chances[beichen_player::entity::living::SLOT_HEAD] = 2.0;
        }
        raider.patrolling = true;
    }
}

/// `RangedCrossbowAttackGoal` → `Pillager.performCrossbowAttack` →
/// `CrossbowItem.performShooting(level, shooter, hand, weapon, 1.6F,
/// this.rangedAttackUncertainty(serverLevel), target)`
/// (`CrossbowAttackMob`, 26.3; `Pillager`).
///
/// One arrow (no Multishot), shot along the target-override vector
/// (`CrossbowItem.shootProjectile`): the direction to the
/// target's y+1/3 plus `distance * 0.2`, velocity `1.6`, the
/// difficulty-scaled uncertainty. `ProjectileWeaponItem.createProjectile`
/// does not call `setBaseDamageFromMob`, so the arrow keeps the default
/// base damage 2.0.
pub fn shoot_crossbow(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some((eye, uncertainty, level)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let h = mob.dims().1 as f64;
        let eye = Vec3::new(e.pos.x, e.pos.y - h / 2.0 + h * 0.85, e.pos.z);
        Some((
            eye,
            // `this.rangedAttackUncertainty(serverLevel)`
            // (`CrossbowAttackMob` in 26.3 routes the uncertainty
            // through the same hook; illagers keep the interface default
            // `14 - difficulty * 4`).
            crate::mobs::ranged_attack_uncertainty(server, mob.type_name()),
            e.level,
        ))
    }) else {
        return;
    };
    let Some(t) = crate::mobs::resolve_entity_ref(server, target) else { return };
    let xd = t.pos.x - eye.x;
    let yd = (t.pos.y + t.bb_height as f64 / 3.0) - (eye.y - 0.1);
    let zd = t.pos.z - eye.z;
    let dist = (xd * xd + zd * zd).sqrt();
    let spawn = Vec3::new(eye.x, eye.y - 0.1 + 0.25, eye.z);
    // The arrow's own `Entity.random` stream carries the launch spread
    // (`Projectile.getMovementToShoot`, `Projectile`); the
    // spawned arrow continues that stream (`spawn_entity_built`).
    entities::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let vel = crate::mobs::shoot_direction(
            xd,
            yd + dist * 0.20000000298023224,
            zd,
            1.6,
            uncertainty,
            rng,
        );
        let (yaw, pitch) = crate::mobs::velocity_rotations(vel);
        (
            EntData::Arrow {
                base_damage: 2.0,
                crit: false,
                pickup: 0,
                life: 0,
                in_ground: false,
                in_ground_time: 0,
                in_block_state: None,
                pierce: 0,
                owner: Some(eid),
                spectral: false,
                potion: None,
                potion_scale: 1.0,
                fired_from_weapon: None,
                pierced_killed: Vec::new(),
                pickup_item: None,
            },
            vel,
            yaw,
            pitch,
        )
    });
    // Clear `minecraft:charged_projectiles` on the held crossbow and broadcast
    // the updated hand stack so watching clients drop the loaded-crossbow pose.
    set_crossbow_charged(server, eid, false);
    // `CROSSBOW_SHOOT` at the shooter (`CrossbowItem`) —
    // `getShotPitch(livingEntity.getRandom(), index)`, the shooter's own
    // `Entity.random` stream.
    let pitch = server
        .entity_random(eid)
        .map(|rng| 1.0 / (rng.next_f32() * 0.5 + 1.8) + 0.63)
        .unwrap_or(1.0);
    broadcast_sound(server, level, "minecraft:item.crossbow.shoot", eye, SoundSource::Hostile, 1.0, pitch);
}

/// Populate or clear `minecraft:charged_projectiles` on a mob's held crossbow
/// and broadcast the updated equipment slot to viewers.
pub fn set_crossbow_charged(server: &mut beichen_state::ServerState, eid: i32, charged: bool) {
    let hand = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let main = &mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
        let off = &mob.living.equipment[beichen_player::entity::living::SLOT_OFFHAND];
        let (slot_idx, hand) = if main.item.name() == "minecraft:crossbow" {
            (beichen_player::entity::living::SLOT_MAINHAND, mc_ai::Hand::MainHand)
        } else if off.item.name() == "minecraft:crossbow" {
            (beichen_player::entity::living::SLOT_OFFHAND, mc_ai::Hand::OffHand)
        } else {
            return;
        };
        let templates = if charged {
            let arrow_id = mc_data::item::Item::from_name("minecraft:arrow")
                .map(|i| i.0 as i32)
                .unwrap_or(0);
            if arrow_id == 0 {
                Vec::new()
            } else {
                vec![mc_protocol::item::ItemStackTemplate {
                    item: arrow_id,
                    count: 1,
                    patch: Default::default(),
                }]
            }
        } else {
            Vec::new()
        };
        let stack = &mut mob.living.equipment[slot_idx];
        let already = matches!(
            stack.patch.get(mc_data::components::CHARGED_PROJECTILES),
            Some(mc_protocol::item::DataComponent::ItemStackTemplates(cur)) if cur == &templates
        );
        if already {
            return;
        }
        stack.patch.set(
            mc_data::components::CHARGED_PROJECTILES,
            mc_protocol::item::DataComponent::ItemStackTemplates(templates),
        );
        hand
    };
    crate::mobs::core::ai_actions::broadcast_mob_use_equipment(server, eid, hand);
}

/// `Vex.setIsCharging` — `DATA_FLAGS_ID` bit 0 (`Vex`).
pub fn set_vex_charging(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Vex { charging, .. } = &mut mob.variant else { return };
    if *charging == value {
        return;
    }
    *charging = value;
    e.push_meta(EntityDataItem::new(
        16,
        EntityDataValue::Byte(if value { 1 } else { 0 }),
    ));
    e.meta_rev += 1;
}

/// `Pillager.setChargingCrossbow` — `DATA_IS_CHARGING_CROSSBOW` (metadata 17,
/// `Pillager`).
pub fn set_charging_crossbow(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Pillager { charging_crossbow, .. } = &mut mob.variant else { return };
    if *charging_crossbow == value {
        return;
    }
    *charging_crossbow = value;
    e.push_meta(EntityDataItem::new(17, EntityDataValue::Boolean(value)));
    e.meta_rev += 1;
}

/// `SpellcasterIllager.setIsCastingSpell` — the `currentSpell` field plus the
/// synched `DATA_SPELL_CASTING_ID` byte (`SpellcasterIllager`).
pub fn set_spell_casting(server: &mut beichen_state::ServerState, eid: i32, spell: u8) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    match &mut mob.variant {
        MobVariant::Evoker { current_spell, .. }
        | MobVariant::Illusioner { current_spell, .. } => {
            if *current_spell == spell {
                return;
            }
            *current_spell = spell;
        }
        _ => return,
    }
    e.push_meta(EntityDataItem::new(17, EntityDataValue::Byte(spell as i8)));
    e.meta_rev += 1;
}

/// `Evoker.EvokerAttackSpellGoal.createSpellEntity`'s spawn half: one
/// `EvokerFangs` at `(x, y, z)` with the given yaw (radians → degrees,
/// `EvokerFangs`) and warmup delay.
pub fn summon_fangs(server: &mut beichen_state::ServerState, eid: i32, x: f64, y: f64, z: f64, angle: f32, delay: i32) {
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    // `setPos(x, y, z)` on a 0.5 x 0.8 box; the store keeps the centre.
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:evoker_fangs").y;
    let pos = Vec3::new(x, y + half_y, z);
    entities::spawn_entity(
        server,
        level,
        EntData::EvokerFangs {
            warmup: delay,
            life: 22,
            sent_spike_event: false,
            owner: Some(eid),
        },
        pos,
        Vec3::ZERO,
        angle * 57.295776,
        0.0,
        Some(eid),
    );
}

/// `Evoker.EvokerSummonSpellGoal.performSpellCasting` (`Evoker`):
/// `finalizeSpawn(..., MOB_SUMMONED, null)`, owner, bound origin, and the
/// rolled limited life `20 * (30 + random.nextInt(90))`.
pub fn summon_vex(server: &mut beichen_state::ServerState, eid: i32, x: f64, y: f64, z: f64) {
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    let Some(vex_eid) = crate::mobs::spawn_summoned_mob(server, level, "minecraft:vex", x, y, z) else {
        return;
    };
    // `EvokerSummonSpellGoal.performSpellCasting` (`Evoker`) —
    // `vex.setLimitedLife(20 * (30 + Evoker.this.random.nextInt(90)))`, the
    // evoker's own `Entity.random` stream.
    let summoner_uuid = server.entity_of(eid).map(|e| e.uuid);
    let life = server
        .entity_random(eid)
        .map(|rng| 20 * (30 + rng.next_int(90)))
        .unwrap_or(600);
    let bound = mc_data::math::BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
    if let Some(e) = server.entity_of_mut(vex_eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Vex { owner, owner_uuid, bound_origin, has_limited_life, limited_life_ticks, .. } =
                &mut mob.variant
            {
                *owner = Some(eid);
                *owner_uuid = summoner_uuid;
                *bound_origin = Some(bound);
                *has_limited_life = true;
                *limited_life_ticks = life;
            }
        }
    }
}

/// `EvokerWololoSpellGoal.performSpellCasting` (`Evoker`):
/// `sheep.setColor(DyeColor.RED)` when the sheep is still alive.
pub fn wololo_sheep(server: &mut beichen_state::ServerState, target: i32) {
    let Some(e) = server.entity_of_mut(target) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Sheep { color, .. } = &mut mob.variant else { return };
    if *color == 14 {
        return;
    }
    *color = 14;
    // `Sheep.DATA_WOOL_ID` — metadata 18: `color & 15 | (sheared ? 16 : 0)`
    // (`living.rs`'s `MobVariant::Sheep` arm).
    e.push_meta(EntityDataItem::new(17 + 1, EntityDataValue::Byte(14)));
    e.meta_rev += 1;
}

/// `Raider.HoldGroundAttackGoal`'s shout (`Raider`): every
/// raider inside `bb.inflate(8, 8, 8)` takes the target (and, on stop, the
/// aggressive flag).
pub fn raider_shout(server: &mut beichen_state::ServerState, eid: i32, target: i32, aggressive: bool) {
    let Some(origin) = server.entity_of(eid).map(|e| (e.level, e.pos)) else { return };
    let (level, pos) = origin;
    let mut ids: Vec<i32> = Vec::new();
    for other in server.level(level).entities.iter() {
        if other.removed || other.eid == eid {
            continue;
        }
        let EntData::Mob(mob) = &other.data else { continue };
        if !is_raider_type(mob.type_name()) {
            continue;
        }
        let p = other.feet_pos();
        if (p.x - pos.x).abs() <= 8.0 && (p.y - pos.y).abs() <= 8.0 && (p.z - pos.z).abs() <= 8.0 {
            ids.push(other.eid);
        }
    }
    for id in ids {
        // `Raider` (start) (stop): `setTarget`, then `setAggressive(true)`.
        crate::mobs::set_mob_target(server, id, Some(target));
        if aggressive {
            if let Some(e) = server.entity_of_mut(id) {
                if let EntData::Mob(mob) = &mut e.data {
                    mob.ai.state.aggressive = true;
                }
            }
        }
    }
}

/// `PatrollingMonster.LongDistancePatrolGoal`'s leader broadcast
/// (`PatrollingMonster`): companions within 16 blocks take the
/// leader's patrol target.
pub fn set_patrol_target_nearby(server: &mut beichen_state::ServerState, eid: i32, pos: mc_data::math::BlockPos) {
    let Some((level, origin)) = server.entity_of(eid).map(|e| (e.level, e.pos)) else { return };
    let mut ids: Vec<i32> = Vec::new();
    for other in server.level(level).entities.iter() {
        if other.removed || other.eid == eid {
            continue;
        }
        let EntData::Mob(mob) = &other.data else { continue };
        if !mc_ai::goals::is_patrolling_monster(mob.type_name()) {
            continue;
        }
        let p = other.feet_pos();
        if (p.x - origin.x).abs() <= 16.0
            && (p.y - origin.y).abs() <= 16.0
            && (p.z - origin.z).abs() <= 16.0
        {
            ids.push(other.eid);
        }
    }
    for id in ids {
        if let Some(e) = server.entity_of_mut(id) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Vindicator { raider, .. }
                | MobVariant::Pillager { raider, .. }
                | MobVariant::Evoker { raider, .. }
                | MobVariant::Illusioner { raider, .. } = &mut mob.variant
                {
                    raider.patrol_target = Some(pos);
                    raider.patrolling = true;
                }
            }
        }
    }
}

/// `Vex.VexMoveControl.tick` (`Vex`) — the custom flight
/// Pure per-entity core of [`vex_move_control`] shared by serial and parallel travel.
pub(crate) fn vex_move_control_entity(e: &mut beichen_player::entity::store::NonPlayerEntity) {
    let EntData::Mob(mob) = &mut e.data else { return };
    let (w, h) = mob.dims();
    let size = w.max(h) as f64;
    let target_pos = mob.ai.state.target.as_ref().map(|t| (t.pos.x, t.pos.z));
    let state = &mut mob.ai.state;
    let control = &mut mob.ai.controls.move_control;
    if control.operation != mc_ai::MoveOp::MoveTo {
        return;
    }
    let delta = Vec3::new(
        control.wanted_x - state.pos.x,
        control.wanted_y - state.pos.y,
        control.wanted_z - state.pos.z,
    );
    let len = (delta.x * delta.x + delta.y * delta.y + delta.z * delta.z).sqrt();
    if len < size {
        control.operation = mc_ai::MoveOp::Wait;
        state.delta_movement = Vec3::new(
            state.delta_movement.x * 0.5,
            state.delta_movement.y * 0.5,
            state.delta_movement.z * 0.5,
        );
        return;
    }
    let scale = control.speed_modifier * 0.05 / len;
    state.delta_movement = Vec3::new(
        state.delta_movement.x + delta.x * scale,
        state.delta_movement.y + delta.y * scale,
        state.delta_movement.z + delta.z * scale,
    );
    match target_pos {
        Some((tx, tz)) => {
            let yaw = -((mc_ai::mth::atan2(tx - state.pos.x, tz - state.pos.z) as f32)
                * 57.295776);
            state.y_rot = yaw;
            state.y_body_rot = yaw;
        }
        None => {
            let yaw = -((mc_ai::mth::atan2(state.delta_movement.x, state.delta_movement.z) as f32)
                * 57.295776);
            state.y_rot = yaw;
            state.y_body_rot = yaw;
        }
    }
    e.y_rot = state.y_rot;
}

/// Pure per-entity core of [`travel_vex`] shared by serial and parallel travel.
pub(crate) fn travel_vex_entity(e: &mut beichen_player::entity::store::NonPlayerEntity) {
    vex_move_control_entity(e);
    let EntData::Mob(mob) = &mut e.data else { return };
    let (_, h) = mob.dims();
    let state = &mut mob.ai.state;
    state.pos = Vec3::new(
        state.pos.x + state.delta_movement.x,
        state.pos.y + state.delta_movement.y,
        state.pos.z + state.delta_movement.z,
    );
    state.delta_movement = Vec3::new(
        state.delta_movement.x * 0.9100000262260437,
        state.delta_movement.y * 0.9800000190734863,
        state.delta_movement.z * 0.9100000262260437,
    );
    e.pos = Vec3::new(state.pos.x, state.pos.y + h as f64 / 2.0, state.pos.z);
    // The store velocity is the body's `deltaMovement` (`sync_mob_body`
    // re-seeds `state.delta_movement` from it each tick).
    e.vel = state.delta_movement;
    e.on_ground = false;
    state.on_ground = false;
}

/// control that pushes the velocity towards `wanted`, then faces the target
/// (or the movement direction when there is none).
pub fn vex_move_control(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        vex_move_control_entity(e);
    }
}

/// `Vex.tick`'s movement (`Vex`) — `noPhysics` is set for the
/// whole tick, so `Entity.move` teleports the position by the velocity with
/// no collision, and `travelInAir`'s tail applies the `(0.91, 0.98, 0.91)`
/// friction. `noGravity` keeps the y term intact.
pub fn travel_vex(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        travel_vex_entity(e);
    }
}

/// `EntityReference` resolution of a vex's owner (`Vex.getOwner`, `Vex`): a
/// vex loaded from its save knows the owner only by UUID, so the live entity id is looked up
/// while it is still unresolved. A removed owner keeps its id, as the reference does.
pub fn resolve_vex_owner(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(uuid) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match &mob.variant {
            MobVariant::Vex { owner: None, owner_uuid: Some(uuid), .. } => Some(*uuid),
            _ => None,
        },
        _ => None,
    }) else {
        return;
    };
    let Some(owner) = server.find_entity_by_uuid(uuid) else { return };
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Vex { owner: slot, .. } = &mut mob.variant {
                *slot = Some(owner);
            }
        }
    }
}

/// `Vex.tick`'s tail (`Vex`): `setNoGravity(true)` and the
/// limited-life damage (`life_ticks` reaching 0 deals 1.0 starve damage and
/// resets the counter to 20).
pub fn post_travel_vex(server: &mut beichen_state::ServerState, eid: i32) {
    let (limited, ticks) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match mob.variant {
            MobVariant::Vex { has_limited_life, limited_life_ticks, .. } => {
                (has_limited_life, limited_life_ticks)
            }
            _ => return,
        }
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.no_gravity = true;
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.state.no_gravity = true;
        }
    }
    if !limited {
        return;
    }
    let next = ticks - 1;
    if next <= 0 {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Vex { limited_life_ticks, .. } = &mut mob.variant {
                    *limited_life_ticks = 20;
                }
            }
        }
        let src = beichen_combat::health::mk_simple_source("minecraft:starve");
        crate::mobs::hurt_mob(server, eid, &src, 1.0, None);
    } else if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Vex { limited_life_ticks, .. } = &mut mob.variant {
                *limited_life_ticks = next;
            }
        }
    }
}

/// `PatrollingMonster.setPatrolLeader` (`PatrollingMonster`),
/// `findPatrolTarget` and the leader banner
/// (`PatrollingMonster.finalizeSpawn`) — the patrol-spawn path
/// (`PatrolSpawner`).
pub fn set_patrol_leader(server: &mut beichen_state::ServerState, eid: i32, is_leader: bool) {
    let Some(base) = server.entity_of(eid).map(|e| e.pos) else { return };
    // `PatrollingMonster.findPatrolTarget` (`PatrollingMonster`) —
    // `-500 + this.random.nextInt(1000)` per axis, the leader's own
    // `Entity.random` stream.
    let Some((dx, dz)) = server
        .entity_random(eid)
        .map(|rng| (rng.next_int(1000), rng.next_int(1000)))
    else {
        return;
    };
    let target = mc_data::math::BlockPos::new(
        (base.x.floor() as i32) - 500 + dx,
        base.y.floor() as i32,
        (base.z.floor() as i32) - 500 + dz,
    );
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let raider = match &mut mob.variant {
        MobVariant::Vindicator { raider, .. }
        | MobVariant::Pillager { raider, .. }
        | MobVariant::Evoker { raider, .. }
        | MobVariant::Illusioner { raider, .. } => raider,
        _ => return,
    };
    raider.patrolling = true;
    if is_leader {
        raider.patrol_leader = true;
        raider.patrol_target = Some(target);
    }
    // Mirror into the AI body so this tick's goal pass sees the patrol state.
    mob.ai.state.patrolling = raider.patrolling;
    mob.ai.state.patrol_leader = raider.patrol_leader;
    mob.ai.state.patrol_target = raider.patrol_target;
    if raider.patrol_leader {
        give_leader_banner(mob);
    }
}

/// `Raid.getOminousBannerInstance` and the 2.0 head drop chance
/// (`PatrollingMonster`).
fn give_leader_banner(mob: &mut MobData) {
    if let Some(banner) = crate::raids::ominous_banner_item() {
        mob.living.equipment[beichen_player::entity::living::SLOT_HEAD] = banner;
        mob.living.drop_chances[beichen_player::entity::living::SLOT_HEAD] = 2.0;
    }
}

/// `EvokerFangs.tick` (`EvokerFangs`) for an `EntData::EvokerFangs`
/// entry.
pub fn tick_fangs(server: &mut beichen_state::ServerState, eid: i32) {
    let (warmup, life, sent, owner, pos, level) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::EvokerFangs { warmup, life, sent_spike_event, owner } = &e.data else {
            return;
        };
        (*warmup, *life, *sent_spike_event, *owner, e.pos, e.level)
    };
    let next_warmup = warmup - 1;
    if next_warmup < 0 {
        if next_warmup == -8 {
            deal_fangs_damage(server, level, pos, owner, eid);
        }
        let mut next_sent = sent;
        if !next_sent {
            entities::broadcast_entity_event(server, eid, mc_data::entity_event::START_ATTACKING);
            broadcast_fangs_sound(server, eid, pos);
            next_sent = true;
        }
        let next_life = life - 1;
        if next_life < 0 {
            server.remove_entity(eid);
            return;
        }
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::EvokerFangs { warmup, life, sent_spike_event, .. } = &mut e.data {
                *warmup = next_warmup;
                *life = next_life;
                *sent_spike_event = next_sent;
            }
            e.bump_tick();
        }
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::EvokerFangs { warmup, .. } = &mut e.data {
            *warmup = next_warmup;
        }
        e.bump_tick();
    }
}

/// `EvokerFangs.tick` (`EvokerFangs`) queries living entities
/// in the fangs' level. `dealDamageTo` applies damage to each eligible non-owner, and returns before
/// the hit when `currentOwner.isAlliedTo(entity)`: the owner's team mates, and for an evoker the other
/// illagers and its vexes (`Evoker.considersEntityAsAlly`).
fn deal_fangs_damage(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: Vec3, owner: Option<i32>, eid: i32) {
    let half = Vec3::new(0.5 / 2.0 + 0.2, 0.8 / 2.0, 0.5 / 2.0 + 0.2);
    let (min, max) = (
        Vec3::new(pos.x - half.x, pos.y - half.y, pos.z - half.z),
        Vec3::new(pos.x + half.x, pos.y + half.y, pos.z + half.z),
    );
    let mut victims: Vec<i32> = Vec::new();
    for other in server.level(level).entities.iter() {
        if other.removed || other.eid == eid || Some(other.eid) == owner {
            continue;
        }
        let EntData::Mob(mob) = &other.data else { continue };
        if mob.living.dead || mob.living.health <= 0.0 {
            continue;
        }
        let p = other.feet_pos();
        if p.x >= min.x - 1.0e-6
            && p.x <= max.x + 1.0e-6
            && p.y >= min.y - 1.0e-6
            && p.y <= max.y + 1.0e-6
            && p.z >= min.z - 1.0e-6
            && p.z <= max.z + 1.0e-6
        {
            victims.push(other.eid);
        }
    }
    for (pid, p) in server.players().players.iter() {
        if p.level != level || p.dead || Some(*pid) == owner {
            continue;
        }
        if p.pos.x >= min.x - 1.0e-6
            && p.pos.x <= max.x + 1.0e-6
            && p.pos.y >= min.y - 1.0e-6
            && p.pos.y <= max.y + 1.0e-6
            && p.pos.z >= min.z - 1.0e-6
            && p.pos.z <= max.z + 1.0e-6
        {
            victims.push(*pid);
        }
    }
    for victim in victims {
        if owner.is_some_and(|o| crate::mobs::alert::is_allied_to(server, o, victim)) {
            continue;
        }
        if server.players().players.contains_key(&victim) {
            let src = beichen_combat::health::mk_simple_source("minecraft:indirect_magic");
            beichen_combat::health::hurt_player_with_attacker(server, victim, src, 6.0, None, owner);
        } else {
            let src = beichen_combat::health::mk_simple_source("minecraft:indirect_magic");
            crate::mobs::hurt_mob(server, victim, &src, 6.0, owner);
        }
    }
}

/// `EvokerFangs`'s spike sound: `handleEntityEvent(4)` plays
/// `EVOKER_FANGS_ATTACK` at `random * 0.2 + 0.85` pitch
/// (`EvokerFangs`) — `this.random` of the fangs entity, its
/// own `Entity.random` stream.
fn broadcast_fangs_sound(server: &mut beichen_state::ServerState, eid: i32, pos: Vec3) {
    let pitch = server
        .entity_random(eid)
        .map(|rng| rng.next_f32() * 0.2 + 0.85)
        .unwrap_or(0.95);
    broadcast_sound(server, server.entity_level(eid), "minecraft:entity.evoker_fangs.attack", pos, SoundSource::Hostile, 1.0, pitch);
}
