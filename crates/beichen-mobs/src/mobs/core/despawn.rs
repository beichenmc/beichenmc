#[allow(unused_imports)]
use rustc_hash::FxHashMap;

#[allow(unused_imports)]
use mc_ai::brain::{MemoryModuleType, MemoryValue};
#[allow(unused_imports)]
use mc_ai::{AiAction, Difficulty as AiDifficulty, EntityRef, GoalCtx, MobWorld, PathMob, RandomSource};
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, Vec3};
#[allow(unused_imports)]
use mc_loot::{
    base_experience_reward, DamageSourceInfo, EntityEquipment, EntityFlagsState,
    EntityInfo, EquippedItem, LootContext,
};
#[allow(unused_imports)]
use mc_physics::{BlockGetter, Kinematics, StepKind};
#[allow(unused_imports)]
use mc_protocol::item::ItemStack;
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput};
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant;
#[allow(unused_imports)]
use rand::Rng;

#[allow(unused_imports)]
use beichen_combat::health::{self, McRand};
#[allow(unused_imports)]
use beichen_player::Player;
#[allow(unused_imports)]
use beichen_player::conn::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::living::{MobData, MobVariant};
#[allow(unused_imports)]
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt};
#[allow(unused_imports)]
use beichen_player::entity::store::{EntData, NonPlayerEntity, PhysicsWorld};
#[allow(unused_imports)]
use beichen_state::features::Feature;
#[allow(unused_imports)]
use beichen_state::level::{Level, LevelId};
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::LevelAccess as _;

#[allow(unused_imports)]
use crate::entities::{self, broadcast_entity_event, broadcast_sound};
#[allow(unused_imports)]
use beichen_state::ServerState;
use beichen_gameplay_world::WorldOps as _;
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// despawn
// ---------------------------------------------------------------------------

/// `level.getEntitiesOfClass(ServerPlayer.class, box.inflate(r))` for a
/// non-player entity — the `SUMMONED_ENTITY` player sweep of
/// `CarvedPumpkinBlock.spawnGolemInWorld` (`CarvedPumpkinBlock`) and
/// `WitherSkullBlock.checkSpawn` (`WitherSkullBlock`, inflate 50).
/// Returns the matching player eids in `players` map order.
pub fn players_near_entity(server: &beichen_state::ServerState, eid: i32, inflate: f64) -> Vec<i32> {
    let Some(e) = server.entity_of(eid) else { return Vec::new() };
    let (w, h) = e.kind.dims();
    let (w, h) = (w as f64, h as f64);
    let box_ = mc_data::math::Aabb::new(
        e.pos.x - w / 2.0,
        e.pos.y - h / 2.0,
        e.pos.z - w / 2.0,
        e.pos.x + w / 2.0,
        e.pos.y + h / 2.0,
        e.pos.z + w / 2.0,
    );
    let area = entities::inflate_uniform(&box_, inflate);
    server
        .players().players
        .iter()
        .filter(|(_, p)| {
            p.level == e.level && area.intersects(&beichen_combat::health::player_hitbox(p.pos))
        })
        .map(|(pid, _)| *pid)
        .collect()
}

/// `Mob.isPersistenceRequired() || Mob.requiresCustomPersistence()`
/// (`Mob`, 26.3): the predicate `Mob.checkDespawn` gates its
/// discard rolls with (`Mob`), and `NaturalSpawner.createState`
/// skips a mob that matches before it counts the mob cap (`NaturalSpawner`).
/// A passenger or leashed mob is never removed; so is a raider with a current
/// raid (`Raider`, `raids::requires_custom_persistence`). More
/// subclasses extend `requiresCustomPersistence` — `Axolotl.fromBucket()`
/// (`Axolotl`), `AbstractFish.fromBucket()`
/// (`AbstractFish`), `AbstractNautilus.isTame()`
/// (`AbstractNautilus`), `Enderman.getCarriedBlock()`
/// (`Enderman`) and `SulfurCube`'s body item or bucket flag
/// (`SulfurCube`).
pub fn is_persistent(e: &NonPlayerEntity, mob: &MobData) -> bool {
    mob.persistence_required
        || e.vehicle.is_some()
        || mob.leash.is_some()
        || crate::raids::requires_custom_persistence(mob)
        || matches!(
            mob.variant,
            MobVariant::Axolotl { from_bucket: true, .. }
                | MobVariant::Cod { from_bucket: true }
                | MobVariant::Salmon { from_bucket: true, .. }
                | MobVariant::TropicalFish { from_bucket: true, .. }
                | MobVariant::Pufferfish { from_bucket: true, .. }
                // `AbstractNautilus.requiresCustomPersistence` (`AbstractNautilus`):
                // `super || isTame()` (the zombie nautilus is never tamed in the port's model).
                | MobVariant::Nautilus { tame: true, .. }
                // `Enderman.requiresCustomPersistence` (`Enderman`).
                | MobVariant::Enderman { carried: Some(_), .. }
                // `SulfurCube.requiresCustomPersistence` (`SulfurCube`):
                // `super || hasBodyItem() || fromBucket()`.
                | MobVariant::SulfurCube { from_bucket: true, .. }
        )
        // `SulfurCube.hasBodyItem()` (`SulfurCube`): the swallowed item rides
        // the body equipment slot.
        || (matches!(mob.variant, MobVariant::SulfurCube { .. })
            && !mob.living.equipment[beichen_player::entity::living::SLOT_BODY].is_empty())
}

/// `Mob.checkDespawn` (`Mob`, 26.3) —
/// peaceful purge, the 128-block instant despawn, the 32-block/600-tick 1/800
/// roll and the `noActionTime` reset. The nearest-player distance comes from
/// the per-level grid rebuilt once per tick
/// (`EntityStore::rebuild_player_grid`): O(1) per mob, and the grid answers
/// "no player in the level" as `None` (`EntityGetter`).
///
/// 26.3 folded the persistent-mob arm into the distance block: `isPersistent`
/// (`isPersistenceRequired() || requiresCustomPersistence()`) now only
/// gates the two discard rolls, so a persistent mob keeps
/// counting `noActionTime` outside the 32-block window and resets it inside,
/// where 26.2 reset it on every tick. `Raider.canJoinRaid` reads that counter
/// (`Raid.MAX_NO_ACTION_TIME`, `Raid`), so a raider parked far from
/// every player now ages out of a raid exactly like vanilla's.
/// Pure `MobCategory` soft/hard despawn distances with Paper `despawn-ranges`
/// overrides applied (`None` = vanilla default).
#[inline]
pub(crate) fn despawn_distances_of_mob(
    mob: &MobData,
    ranges: &beichen_paper::DespawnRanges,
) -> (f64, f64) {
    let cat = crate::spawning::category_of_type(mob.type_id());
    let vanilla_soft = beichen_player::entity::store::NO_DESPAWN_DISTANCE;
    let vanilla_hard = cat.map(|c| c.despawn_distance() as f64).unwrap_or(128.0);
    match cat {
        Some(c) => (
            ranges.soft_distance(c.name(), vanilla_soft),
            ranges.hard_distance(c.name(), vanilla_hard),
        ),
        None => (vanilla_soft, vanilla_hard),
    }
}

/// Pure narrow `Mob.checkDespawn` (no `&mut Server`): updates `no_action_time`,
/// marks `e.removed = true` and emits `RemoveEntityEffect(Despawn)` into `effects`.
pub fn evaluate_despawn(
    sim: &beichen_state::player_view::TickContext<'_>,
    level: LevelId,
    e: &mut NonPlayerEntity,
    nearest: Option<f64>,
    effects: &mut beichen_state::domains::EffectQueue,
) -> bool {
    evaluate_despawn_with_unload_delay(sim, level, e, nearest, false, effects)
}

/// Like [`evaluate_despawn`], additionally honoring Paper's `delay-chunk-unloads-by`
/// quit-grace window: when `nearest` is `None` (zero non-spectator players remain in
/// the dimension) while the mob's chunk is still entity-ticking under an active
/// player-quit grace ticket (`unload_delay_active`), non-persistent despawnable mobs
/// (excluding named, persistent, riding, leashed, raid, boss, and passive mobs) are
/// immediately despawned.
pub(crate) fn evaluate_despawn_with_unload_delay(
    sim: &beichen_state::player_view::TickContext<'_>,
    level: LevelId,
    e: &mut NonPlayerEntity,
    nearest: Option<f64>,
    unload_delay_active: bool,
    effects: &mut beichen_state::domains::EffectQueue,
) -> bool {
    let (persist, remove_far, no_action, peaceful_purge, soft_dist, hard_dist) = {
        let EntData::Mob(mob) = &e.data else { return false };
        let peaceful_purge = sim.difficulty_damage() == damage::Difficulty::Peaceful
            && !mc_data::entity::EntityType(mob.type_id()).record().allowed_in_peaceful;
        let (soft_dist, hard_dist) =
            despawn_distances_of_mob(mob, &sim.knobs.paper_world.despawn_ranges);
        (
            is_persistent(e, mob),
            mob.remove_when_far_away(
                e.tick_count(),
                nearest.unwrap_or(f64::MAX),
                e.custom_name.is_some(),
            ),
            mob.no_action_time,
            peaceful_purge,
            soft_dist,
            hard_dist,
        )
    };
    if peaceful_purge {
        e.removed = true;
        effects.push_removal(level, e.eid, beichen_player::entity::store::RemovalCause::Despawn);
        return true;
    }
    let Some(d2) = nearest else {
        if unload_delay_active && !persist && remove_far && e.custom_name.is_none() {
            e.removed = true;
            effects.push_removal(level, e.eid, beichen_player::entity::store::RemovalCause::Despawn);
            return true;
        }
        return false;
    };
    let despawn_sqr = hard_dist * hard_dist;
    let no_despawn_sqr = soft_dist * soft_dist;
    if !persist && d2 > despawn_sqr && remove_far {
        e.removed = true;
        effects.push_removal(level, e.eid, beichen_player::entity::store::RemovalCause::Despawn);
        return true;
    }
    let rolled = !persist && no_action > 600 && e.random.next_int(800) == 0;
    if rolled && d2 > no_despawn_sqr && remove_far {
        e.removed = true;
        effects.push_removal(level, e.eid, beichen_player::entity::store::RemovalCause::Despawn);
        return true;
    } else if d2 < no_despawn_sqr {
        if let EntData::Mob(mob) = &mut e.data {
            mob.no_action_time = 0;
        }
    }
    false
}

pub(crate) fn check_despawn(server: &mut beichen_state::ServerState, eid: i32) {
    // `WitherBoss.checkDespawn` (`WitherBoss`): peaceful discards
    // (the record's `allowed_in_peaceful` is false), otherwise the wither is
    // persistent (`noActionTime = 0`).
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Wither { .. })
    ) {
        if wither::check_despawn(server, eid) {
            return;
        }
        return;
    }
    let level = server.entity_level(eid);
    let li = level.0 as usize;
    let despawned = {
        let (core, worlds, _, effects) = server.state_split_mut();
        let lvl = &mut worlds.levels[li];
        let sim = beichen_state::player_view::TickContext::from_core(
            core,
            level,
            lvl.world_ticks.game_time(),
            lvl.spec,
        );
        let (nearest, unload_delay_active) = {
            let Some(e) = lvl.entities.get(eid) else { return };
            let EntData::Mob(mob) = &e.data else { return };
            let (_w, h) = mob.dims();
            let feet_y = e.pos.y - h as f64 / 2.0;
            let nearest = lvl.entities.nearest_player_dist_sqr(e.pos.x, feet_y, e.pos.z);
            let unload_delay_active = nearest.is_none() && {
                let cp = mc_data::math::ChunkPos::new(
                    e.pos.x.floor() as i32 >> 4,
                    e.pos.z.floor() as i32 >> 4,
                );
                lvl.world.unload_delay_tickets().covers_entity_ticking(cp)
            };
            (nearest, unload_delay_active)
        };
        let Some(e) = lvl.entities.get_mut(eid) else { return };
        evaluate_despawn_with_unload_delay(&sim, level, e, nearest, unload_delay_active, effects)
    };
    if despawned {
        server.flush_removal_causes();
    }
}

/// The parity probe's entry to `Mob.checkDespawn` (`parity-probe despawn`, `tools/parity/test_despawn_parity.py`):
/// the level's player grid is rebuilt the way `gameplay::entities::tick` rebuilds it, then the mob's check runs alone,
/// without AI or the rest of its tick.
pub fn check_despawn_probe(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(lid) = server.entity_of(eid).map(|e| e.level) else { return };
    let (_, worlds, players_dom, _) = server.state_split_mut();
    let players = &players_dom.players;
    if let Some(li) = worlds.levels.iter().position(|l| l.id == lid) {
        worlds.levels[li].entities.rebuild_player_grid(
            players
                .values()
                .filter(|p| p.level == lid && p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
                .map(|p| (p.pos.x, p.pos.y, p.pos.z)),
        );
    }
    check_despawn(server, eid);
}

/// Probe setup of one mob's despawn state: `noActionTime`, persistence and the entity's random stream (the parity
/// oracle seeds the same SplitMix64 stream, see `VanillaDespawnOracle.Split`).
pub fn despawn_probe_setup(server: &mut beichen_state::ServerState, eid: i32, no_action: i32, persistent: bool, seed: u64) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.no_action_time = no_action;
            mob.persistence_required = persistent;
        }
    }
    if let Some(rng) = server.entity_random(eid) {
        *rng = mc_random::GameRng::from_seed(seed);
    }
}

/// The despawn-relevant state the parity harness's `states`/`tick` fields ask for
/// (`tools/parity/test_despawn_parity.py`), applied through the same server paths the real
/// interactions take: `tie_to` for a leash (`Leashable.setLeashedTo`), `passengers::mount` for a
/// rider (`Entity.startRiding`), the mob's `pick_up_item` for held gear (`Mob.pickUpItem`,
/// `PiglinAi.pickUpItem`, `SulfurCube.pickUpItem`), and the variant fields the NBT loader would
/// have set for the rest (`readAdditionalSaveData`). `holder`/`vehicle` is one extra summoned
/// entity; `item` is the summoned `minecraft:item` to pick up. The mirror of
/// `VanillaDespawnOracle.applyStates`.
pub fn despawn_probe_state(
    server: &mut beichen_state::ServerState,
    eid: i32,
    tick_count: i32,
    states: &[String],
    host: Option<i32>,
    item: Option<i32>,
) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.tick_count = tick_count;
    }
    for state in states {
        match state.as_str() {
            // `Entity.setCustomName` (`Entity`) — `hasCustomName` gates
            // `removeWhenFarAway` of the fish family (`AbstractFish`,
            // `Axolotl`). The name-tag interaction pins persistence separately.
            "named" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    e.custom_name = Some(Box::new(mc_protocol::Text::literal("tagged")));
                }
            }
            // `NameTagItem.interactLivingEntity` (`NameTagItem`):
            // `setCustomName` + `setPersistenceRequired`.
            "tagged" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    e.custom_name = Some(Box::new(mc_protocol::Text::literal("tagged")));
                    if let EntData::Mob(mob) = &mut e.data {
                        mob.persistence_required = true;
                    }
                }
            }
            // `Leashable.setLeashedTo` (`Leashable`): `leashData.holder` set.
            "leashed" => {
                if let Some(host) = host {
                    beichen_gameplay_world::leash::tie_to(server, eid, beichen_player::entity::leash::LeashHolder::Entity(host));
                }
            }
            // `Entity.startRiding` (`Entity`): `vehicle` set on the mob.
            "passenger" => {
                if let Some(host) = host {
                    beichen_gameplay_world::passengers::mount(server, eid, host);
                }
            }
            // `TamableAnimal.setTame(true)` (`TamableAnimal`): the flag bit alone;
            // `removeWhenFarAway` reads `isTame()`, never the owner.
            "tame" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        match &mut mob.variant {
                            MobVariant::Cat { tame, .. } | MobVariant::Wolf { tame, .. } => *tame = true,
                            _ => {}
                        }
                    }
                }
            }
            // `Ocelot`'s `Trusting` (`Ocelot`).
            "trusting" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let MobVariant::Ocelot { trusting, .. } = &mut mob.variant {
                            *trusting = true;
                        }
                    }
                }
            }
            // `Chicken.setChickenJockey` (`Chicken`).
            "jockey" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let MobVariant::Chicken { jockey, .. } = &mut mob.variant {
                            *jockey = true;
                        }
                    }
                }
            }
            // `Raider.setCurrentRaid` (`Raider`): the port keeps the raid's saved id
            // (`raids::requires_custom_persistence`); a dummy id marks a current raid.
            "in_raid" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let Some(r) = crate::raids::raider_mut(mob) {
                            r.raid_id = Some(0);
                        }
                    }
                }
            }
            // `PatrollingMonster.setPatrolTarget` (`PatrollingMonster`).
            "patrolling" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let Some(r) = crate::raids::raider_mut(mob) {
                            r.patrolling = true;
                            r.patrol_target = Some(mc_data::math::BlockPos::new(0, 64, 0));
                        }
                    }
                }
            }
            // `PatrollingMonster.setPatrolLeader` (`PatrollingMonster`).
            "patrol_leader" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let Some(r) = crate::raids::raider_mut(mob) {
                            r.patrol_leader = true;
                            r.patrolling = true;
                        }
                    }
                }
            }
            // `ZombieVillager.startConverting` (`ZombieVillager`): `isConverting()` is
            // `conversion_time >= 0`.
            "converting" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let MobVariant::ZombieVillager { conversion_time, .. } = &mut mob.variant {
                            *conversion_time = 1000;
                        }
                    }
                }
            }
            // `ZombieVillager.villagerXp` (`ZombieVillager`).
            "xp" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let MobVariant::ZombieVillager { xp, .. } = &mut mob.variant {
                            *xp = 20;
                        }
                    }
                }
            }
            // `Enderman.setCarriedBlock` (`Enderman`): `requiresCustomPersistence`
            // (`Enderman`).
            "carried" => {
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let MobVariant::Enderman { carried, .. } = &mut mob.variant {
                            *carried = mc_data::block::state_from_name_and_props("minecraft:dirt", &[]);
                        }
                    }
                }
            }
            // `PiglinAi.pickUpItem`/`Mob.pickUpItem`/`SulfurCube.pickUpItem` through the server
            // paths: the state names pick the item the summoned entity carries. The piglin's
            // `holdInOffHand` persists unless the item is the bartering currency
            // (`Piglin`, `PiglinAi.BARTERING_ITEM`).
            "gold" => pick_for_despawn_state(server, eid, item, "minecraft:gold_ingot"),
            "loved" => pick_for_despawn_state(server, eid, item, "minecraft:golden_helmet"),
            "equipped" => {
                let ty = server
                    .entity_of(eid)
                    .and_then(|e| match &e.data {
                        EntData::Mob(m) => Some(m.type_name()),
                        _ => None,
                    })
                    .unwrap_or("");
                if ty == "minecraft:piglin" {
                    // `Piglin.holdInMainHand` (`Piglin`) — a weapon, always persistent.
                    pick_for_despawn_state(server, eid, item, "minecraft:crossbow")
                } else {
                    pick_for_despawn_state(server, eid, item, "minecraft:iron_sword")
                }
            }
            // `SulfurCube.pickUpItem`'s `setItemSlot(BODY, …)` (`SulfurCube`):
            // `hasBodyItem` feeds `requiresCustomPersistence`.
            "body_item" => pick_for_despawn_state(server, eid, item, "minecraft:gunpowder"),
            _ => {}
        }
    }
}

/// One `pick_up_item` dispatch for `despawn_probe_state`: the item entity `item` is re-equipped
/// with `stack` first so each state carries its own item.
pub(crate) fn pick_for_despawn_state(server: &mut beichen_state::ServerState, eid: i32, item: Option<i32>, stack: &str) {
    let Some(item_eid) = item else { return };
    let Some(stack) = crate::mobs::equipment::stack_of(stack) else { return };
    if let Some(e) = server.entity_of_mut(item_eid) {
        if let EntData::Item { stack: s, .. } = &mut e.data {
            *s = stack;
        } else {
            return;
        }
    } else {
        return;
    }
    let ty = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.type_name()),
            _ => None,
        })
        .unwrap_or("");
    match ty {
        "minecraft:sulfur_cube" => sulfur_cube::pick_up_item(server, eid, item_eid),
        "minecraft:piglin" | "minecraft:piglin_brute" => piglin::pick_up_item(server, eid, item_eid),
        _ => equipment::pick_up_item(server, eid, item_eid),
    }
}

/// `noActionTime` of a mob, or `None` if it is not a mob (probe readout).
pub fn despawn_probe_no_action(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    match &server.entity_of(eid)?.data {
        EntData::Mob(mob) => Some(mob.no_action_time),
        _ => None,
    }
}

pub(crate) fn discard(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// Public `discard` for the family modules (`Entity.discard()` —
/// `Creeper.explodeCreeper`, `Silverfish.SilverfishMergeWithStoneGoal`).
pub fn discard_mob(server: &mut beichen_state::ServerState, eid: i32) {
    // A discarded wither's `ServerBossEvent` leaves with it
    // (`WitherBoss.stopSeenByPlayer` never runs for a removed entity).
    wither::remove_bar(server, eid);
    discard(server, eid);
}

/// `Player.getItemInHand(hand)` for the family `mobInteract` implementations
/// (`InteractionHand` = packet ordinal 0 main / 1 off).
pub fn player_hand_stack(
    server: &beichen_state::ServerState,
    player: i32,
    hand: i32,
) -> Option<mc_protocol::item::ItemStack> {
    let p = server.players().players.get(&player)?;
    let slot = beichen_gameplay_world::items::hand_slot(p, hand as u8);
    p.inventory.slots.get(slot)?.0.clone()
}

/// `ItemStack.shrink(n)` on the player's used hand — *not* creative-gated
/// (vanilla `Creeper.mobInteract` shrinks the fire charge unconditionally,
/// `Creeper`).
pub fn shrink_hand(server: &mut beichen_state::ServerState, player: i32, hand: i32, n: i32) {
    let Some(p) = server.players_mut().players.get_mut(&player) else { return };
    let slot = beichen_gameplay_world::items::hand_slot(p, hand as u8);
    if let Some(s) = p.inventory.slots.get_mut(slot).and_then(|s| s.0.as_mut()) {
        s.count -= n;
        if s.count <= 0 {
            p.inventory.slots[slot] = mc_protocol::item::Slot(None);
        }
        p.inventory.dirty.insert(slot);
    }
}

/// `EntityInfo` view of a store mob (the `LootContext` `this_entity` /
/// `attacker` params for `die` and the charged-creeper head drop).
/// The `EntityInfo` view is `'static`: the equipment slots are left empty
/// because `EntityEquipment` borrows the mob's stacks and the only caller
/// (`Creeper.killedEntity`'s `charged_creeper/root` table) reads no equipment.
pub fn mob_entity_info(server: &beichen_state::ServerState, eid: i32) -> Option<EntityInfo<'static>> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let (_, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    Some(EntityInfo {
        type_name: Some(mob.type_name()),
        is_living: true,
        pos: Some([feet.x, feet.y, feet.z]),
        flags: EntityFlagsState {
            is_baby: mob.variant.is_baby(),
            ..Default::default()
        },
        equipment: EntityEquipment::default(),
        slime_size: match mob.variant {
            MobVariant::Slime { size, .. }
            | MobVariant::MagmaCube { size, .. }
            | MobVariant::SulfurCube { size, .. } => Some(size),
            _ => None,
        },
        sheared: match mob.variant {
            MobVariant::Sheep { sheared, .. } => Some(sheared),
            _ => None,
        },
        ..Default::default()
    })
}

