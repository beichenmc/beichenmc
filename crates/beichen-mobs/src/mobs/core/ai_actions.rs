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
// M1: `AiAction` application
// ---------------------------------------------------------------------------

/// Apply one mob tick's deferred [`AiAction`]s, in the order the goals queued
/// them (vanilla applies the same calls inline during the goal tick).
/// The village facts an iron golem's goals read for this tick, gathered before
/// the split `MobWorld` borrow: `(sectionsToVillage per section,
/// occupied POIs per section centre, (villager, player) reputations,
/// villagers that want a golem)`.
///
/// Small and bounded: `MoveBackToVillageGoal`/`GolemRandomStrollInVillageGoal`
/// ask about a 5×5×5 section cube (`SectionPos.cube(center, 2)`), and the
/// reputation scan covers the villagers inside the golem's
/// `(10, 8, 10)`-inflated box. Every other mob gets four empty maps — no
/// allocation per tick beyond the empty `HashMap`s, which the compiler builds
/// without heap traffic.
pub(crate) fn village_view_for_golem(
    server: &mut beichen_state::ServerState,
    eid: i32,
) -> (
    std::collections::HashMap<(i32, i32, i32), i32>,
    std::collections::HashMap<(i32, i32, i32), Vec<BlockPos>>,
    std::collections::HashMap<(i32, i32), i32>,
    std::collections::HashSet<i32>,
) {
    let mut sections = std::collections::HashMap::new();
    let mut pois = std::collections::HashMap::new();
    let mut reputations = std::collections::HashMap::new();
    let mut wanters = std::collections::HashSet::new();
    let Some(e) = server.entity_of(eid) else {
        return (sections, pois, reputations, wanters);
    };
    let golem = matches!(&e.data, EntData::Mob(mob) if matches!(mob.variant, MobVariant::IronGolem { .. }));
    let level = e.level;
    // `FoxStrollThroughVillageGoal` (`Fox`) reads the same section distances, but only at night
    // (`StrollThroughVillageGoal`): a bright sky never reaches its candidate weights.
    let night_fox = matches!(&e.data, EntData::Mob(mob) if mob.type_name() == "minecraft:fox")
        && sky_darken_world(&server.level(level).world) >= 4;
    if !golem && !night_fox {
        return (sections, pois, reputations, wanters);
    }
    let feet = e.feet_pos();
    let center = BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    );
    let section = mc_ai::SectionPos::of(center);
    // `SectionPos.cube(SectionPos.of(this.mob), 2)` plus the
    // golem's own section for `MoveBackToVillageGoal`'s `isVillage` gate.
    let radius = 2;
    let mut zero_sections: Vec<mc_ai::SectionPos> = Vec::new();
    for x in section.x - radius..=section.x + radius {
        for y in section.y - radius..=section.y + radius {
            for z in section.z - radius..=section.z + radius {
                let sec = mc_ai::SectionPos::new(x, y, z);
                let distance =
                    crate::raids::sections_to_village(server, level, sec.center());
                // `sections_to_village` defaults to `7` when absent, so skip
                // allocating HashMap entries outside village range.
                if distance < 7 {
                    sections.insert((x, y, z), distance);
                    if distance == 0 {
                        zero_sections.push(sec);
                    }
                }
            }
        }
    }
    // `PoiManager.getInRange(p -> true, sectionPos.center(), 8,
    // Occupancy.IS_OCCUPIED)`, for the sections at distance 0.
    for sec in zero_sections {
        let pois_here = server.level_mut(level).poi.get_in_square(
            |_: &'static beichen_world::poi::PoiTypeDef| true,
            sec.center(),
            8,
            beichen_world::poi::Occupancy::IsOccupied,
        );
        pois.insert(
            (sec.x, sec.y, sec.z),
            pois_here.into_iter().map(|(p, _)| p).collect(),
        );
    }
    // `FoxStrollThroughVillageGoal` only reads `sections` and `pois`, never
    // villager reputations or golem wanters. Skipping the villager scan for
    // night foxes avoids O(foxes * entities) full-store scans in Stage 0.
    if !golem {
        return (sections, pois, reputations, wanters);
    }
    // `level.getNearbyEntities(Villager.class, attackTargeting, golem,
    // golem.getBoundingBox().inflate(10, 8, 10))` and the reputation pairs
    // (`DefendVillageTargetGoal`). Use the spatial entity grid instead of
    // scanning the entire level's entity store.
    let mut villagers: Vec<i32> = Vec::new();
    {
        let query_box = Aabb::new(
            feet.x - 10.6,
            feet.y - 10.0,
            feet.z - 10.6,
            feet.x + 10.6,
            feet.y + 10.0,
            feet.z + 10.6,
        );
        let mut nearby = Vec::new();
        server.level_mut(level).entities.nearby_entity_eids(query_box, &mut nearby);
        let store = &server.level(level).entities;
        for other_eid in nearby {
            let Some(other) = store.get(other_eid) else { continue };
            let EntData::Mob(mob) = &other.data else { continue };
            if mob.type_name() != "minecraft:villager" {
                continue;
            }
            let d = other.pos;
            if (d.x - feet.x).abs() > 10.0 + 0.6 || (d.z - feet.z).abs() > 10.0 + 0.6 {
                continue;
            }
            if (d.y - feet.y).abs() > 8.0 + 2.0 {
                continue;
            }
            villagers.push(other.eid);
        }
    }
    if villagers.is_empty() {
        return (sections, pois, reputations, wanters);
    }
    let uuids: Vec<(i32, uuid::Uuid)> = server
        .players()
        .players
        .iter()
        .map(|(&pid, p)| (pid, p.identity.uuid))
        .collect();
    for villager in &villagers {
        let (wants, reputation): (bool, Vec<(i32, i32)>) = {
            let Some(e) = server.entity_of(*villager) else { continue };
            let EntData::Mob(mob) = &e.data else { continue };
            let beichen_player::entity::living::MobVariant::Villager {
                gossips,
                last_slept,
                golem_detected_until,
                ..
            } = &mob.variant
            else {
                continue;
            };
            // `Villager.wantsToSpawnGolem(timestamp)` (`Villager`):
            // `golemSpawnConditionsMet(gameTime)` and no
            // `GOLEM_DETECTED_RECENTLY` memory.
            let game_time = server.level(level).world_ticks.game_time();
            let wants = *last_slept != 0
                && game_time - *last_slept < 24000
                && *golem_detected_until <= game_time;
            let reputation = uuids
                .iter()
                .map(|(pid, uuid)| (*pid, gossips.get_reputation(*uuid, |_| true)))
                .collect();
            (wants, reputation)
        };
        if wants {
            wanters.insert(*villager);
        }
        for (pid, rep) in reputation {
            reputations.insert((*villager, pid), rep);
        }
    }
    (sections, pois, reputations, wanters)
}

/// `OfferFlowerGoal.stop`'s antenna gift half for a test that drives the goal
/// state machine without the 1/8000 roll.
pub fn apply_antenna_gift_for_test(server: &mut beichen_state::ServerState, golem: i32, target: i32) {
    apply_ai_actions(server, golem, &[AiAction::GiveGolemAntenna { target }]);
}

/// `IronGolem.offerFlower(boolean)` (`IronGolem`) for a test
/// that drives the goal state machine without spinning on the 1/8000 roll.
pub fn apply_offer_flower_for_test(server: &mut beichen_state::ServerState, eid: i32, offer: bool) {
    apply_ai_actions(server, eid, &[AiAction::IronGolemOfferFlower(offer)]);
}

pub(crate) fn apply_ai_actions(server: &mut beichen_state::ServerState, eid: i32, actions: &[AiAction]) {
    for action in actions {
        match *action {
            // `OfferFlowerGoal.stop`'s copper-golem gift
            // (`OfferFlowerGoal`): the poppy in the antenna slot
            // (`CopperGolem.EQUIPMENT_SLOT_ANTENNA` = `EquipmentSlot.SADDLE`,
            // `CopperGolem`) with a guaranteed drop, for a target that
            // accepts the gift and has an empty slot.
            AiAction::GiveGolemAntenna { target } => {
                const GIFT_ACCEPTORS: [&str; 1] = ["minecraft:copper_golem"];
                let accepts = server
                    .entity_of(target)
                    .map(|e| {
                        matches!(&e.data, EntData::Mob(m)
                            if GIFT_ACCEPTORS.contains(&m.type_name()))
                    })
                    .unwrap_or(false);
                if accepts {
                    let empty = server
                        .entity_of(target)
                        .and_then(|e| match &e.data {
                            EntData::Mob(m) => {
                                Some(m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty())
                            }
                            _ => None,
                        })
                        .unwrap_or(false);
                    if empty {
                        let mut poppy = beichen_world::items_nbt::empty_stack();
                        poppy.item = mc_data::item::Item::from_name("minecraft:poppy")
                            .unwrap_or(mc_data::item::Item::AIR);
                        poppy.count = 1;
                        if let Some(e) = server.entity_of_mut(target) {
                            if let EntData::Mob(mob) = &mut e.data {
                                mob.living.equipment[beichen_player::entity::living::SLOT_SADDLE] = poppy;
                                // `OfferFlowerGoal.tick` (`OfferFlowerGoal`):
                                // `setItemSlot(ANTENNA, POPPY)` then `setGuaranteedDrop(ANTENNA)`
                                // (the antenna is `EquipmentSlot.SADDLE`, `CopperGolem`);
                                // `CopperGolem.dropEquipment` then drops it whatever
                                // kills the golem.
                                mob.living.drop_chances[beichen_player::entity::living::SLOT_SADDLE] = 2.0;
                            }
                        }
                        broadcast_mob_equipment(server, target);
                    }
                }
            }
            // `IronGolem.offerFlower(boolean)` (`IronGolem`):
            // `offerFlowerTick = 400` + entity event 11, or `0` + event 34.
            AiAction::IronGolemOfferFlower(offer) => {
                let changed = if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Mob(mob) = &mut e.data {
                        if let MobVariant::IronGolem { offer_flower_tick, .. } = &mut mob.variant {
                            *offer_flower_tick = if offer { 400 } else { 0 };
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if changed {
                    crate::entities::broadcast_entity_event(
                        server,
                        eid,
                        if offer { 11 } else { 34 },
                    );
                }
            }
            // `MeleeAttackGoal.checkAndPerformAttack` → `Mob.doHurtTarget`.
            AiAction::MeleeAttack { target } => {
                do_hurt_target(server, eid, target);
                // `FoxMeleeAttackGoal.checkAndPerformAttack` (`Fox`): `FOX_BITE` after `doHurtTarget`.
                if server.entity_of(eid).is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:fox")) {
                    let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
                    broadcast_sound(server, server.entity_level(eid), "minecraft:entity.fox.bite", pos, SoundSource::Neutral, 1.0, 1.0);
                }
            }
            // `RangedBowAttackGoal` → `performRangedAttack` (`AbstractSkeleton`).
            AiAction::ShootArrow { target, power } => shoot_arrow(server, eid, target, power),
            // `RangedAttackGoal` → `Drowned.performRangedAttack` (`Drowned`).
            AiAction::ThrowTrident { target } => throw_trident(server, eid, target),
            // `RangedCrossbowAttackGoal` / `CrossbowAttack` charge completion:
            // populate `minecraft:charged_projectiles` on the held crossbow so
            // clients switch to the loaded-crossbow arm pose and render the bolt.
            AiAction::LoadCrossbow => illager::set_crossbow_charged(server, eid, true),
            // `RangedCrossbowAttackGoal` → `performCrossbowAttack(this, 1.6F)` (`Pillager`, `Piglin`):
            // the bolt at `MOB_ARROW_POWER` (`CrossbowItem`), base damage 2.0.
            AiAction::ShootCrossbow { target } => illager::shoot_crossbow(server, eid, target),
            // `Mob.setTarget` (`Mob`): the `PathMob` target is the
            // authoritative AI state; the per-type reactions (zombified-piglin
            // anger) run here.
            // `Mob.setTarget(null)` (`Wolf.WolfAvoidEntityGoal` clears it on start and every tick).
            AiAction::ClearTarget => set_mob_target(server, eid, None),
            AiAction::SetTarget(id) => set_mob_target(server, eid, id),
            AiAction::LlamaJoinCaravan { head } => join_llama_caravan(server, eid, head),
            AiAction::LlamaLeaveCaravan { head } => leave_llama_caravan(server, eid, head),
            AiAction::DolphinSetGotFish(got_fish) => set_dolphin_got_fish(server, eid, got_fish),
            AiAction::PandaSneeze(on) => misc::set_panda_sneeze(server, eid, on),
            AiAction::MoveRelativeSelf { speed, input } => move_relative_self(server, eid, speed, input),
            // `HurtByTargetGoal.alertOthers` (`HurtByTargetGoal`) and
            // `ZombifiedPiglin.alertOthers` (`ZombifiedPiglin`).
            AiAction::AlertOthers { target, radius, ignore, recipients } => {
                alert::alert_others(server, eid, target, radius, ignore, recipients);
            }
            // `Mob.setAggressive` (`Mob`) — read-modify-write
            // of the STORED `DATA_MOB_FLAGS_ID` byte (metadata 15), so the
            // NO_AI/LEFTHANDED bits survive the write.
            AiAction::SetAggressive(aggressive) => {
                let Some(e) = server.entity_of_mut(eid) else { continue };
                let EntData::Mob(mob) = &e.data else { continue };
                let flags = mob.mob_flags_byte();
                let next = if aggressive { flags | 4 } else { flags & !4 };
                e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                    15,
                    mc_protocol::metadata::EntityDataValue::Byte(next),
                ));
            }
            // `LivingEntity.completeUsingItem` (`LivingEntity`)
            // for a mob — `finish_using_item_mob` runs `Consumable.onConsume`,
            // the decrement, the `use_remainder` swap and `stopUsingItem`.
            AiAction::FinishUsingItem(hand) => finish_using_item_mob(server, eid, hand),
            // `WanderingTrader.setWanderTarget(null)`
            // (`WanderingTrader`).
            AiAction::SetWanderTarget(target) => {
                let Some(e) = server.entity_of_mut(eid) else { continue };
                let EntData::Mob(mob) = &mut e.data else { continue };
                wandering_trader_goals::set_wander_target(mob, target);
            }
            // `TradeWithPlayerGoal.stop` (`TradeWithPlayerGoal`):
            // `setTradingPlayer(null)`. The trading player is the one whose
            // merchant menu points at this mob, so the write is that player's
            // menu close (`ServerPlayer.closeContainer` →
            // `ClientboundContainerClosePacket`), which is what vanilla's
            // `MerchantMenu.stillValid` produces on its next tick
            // (`AbstractVillager`).
            AiAction::ClearTradingPlayer => {
                let trading = crate::merchant::trading_player_of(&server.players().players, eid);
                if let Some(pid) = trading {
                    let container = server
                        .players().players
                        .get(&pid)
                        .and_then(|p| p.open_menu.as_ref())
                        .map(|m| m.id);
                    if let Some(container) = container {
                        beichen_gameplay_world::inventory::handle_container_close(server, pid, container);
                        let conn = server.players().players.get(&pid).map(|p| p.conn.clone());
                        if let Some(conn) = conn {
                            conn.send(
                                mc_protocol::packets::play_clientbound_world::ContainerClose::ID,
                                &mc_protocol::packets::play_clientbound_world::ContainerClose {
                                    container_id: container,
                                },
                            );
                        }
                    }
                }
            }
            // `LivingEntity.startUsingItem` (`LivingEntity`): the
            // use-hand `SetEquipment` goes out first, then the stored
            // living-flags byte gets bit 1 (`isHandActive`) and bit 2 (off
            // hand) — one dirty entry carries the final byte,
            // as `SynchedEntityData.set` packs the accessor once.
            AiAction::StartUsingItem(hand) => {
                broadcast_mob_use_equipment(server, eid, hand);
                let Some(e) = server.entity_of_mut(eid) else { continue };
                let EntData::Mob(mob) = &mut e.data else { continue };
                let mut changed = mob.living.set_living_entity_flag(1, true).is_some();
                changed |= mob
                    .living
                    .set_living_entity_flag(2, matches!(hand, mc_ai::Hand::OffHand))
                    .is_some();
                let flags = mob.living.living_flags;
                if changed {
                    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                        8,
                        mc_protocol::metadata::EntityDataValue::Byte(flags),
                    ));
                }
            }
            // `LivingEntity.stopUsingItem` (`LivingEntity`) clears only
            // bit 1; bit 2 keeps the hand of the last start, so an off-hand
            // residue stays in the stored byte.
            AiAction::StopUsingItem(_hand) => {
                let Some(e) = server.entity_of_mut(eid) else { continue };
                let EntData::Mob(mob) = &mut e.data else { continue };
                let Some(flags) = mob.living.set_living_entity_flag(1, false) else { continue };
                e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                    8,
                    mc_protocol::metadata::EntityDataValue::Byte(flags),
                ));
            }
            // `Mob.setItemSlot(EquipmentSlot.MAINHAND, stack)` —
            // `UseItemGoal.start`/`stop` (`UseItemGoal`). The drop
            // chance follows vanilla's `setItemSlot` (which does not touch it):
            // `UseItemGoal` puts the potion in the hand for the duration of
            // the use only, so the slot keeps its default 0.085 and the stack
            // itself is not a death drop (it is cleared on `stop`).
            AiAction::SetMainHand(held) => {
                let stack = held_item_stack(held);
                let Some(e) = server.entity_of_mut(eid) else { continue };
                let EntData::Mob(mob) = &mut e.data else { continue };
                let was_shown = !mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty();
                let shown = !stack.is_empty();
                mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = stack;
                if shown || was_shown {
                    broadcast_mob_equipment(server, eid);
                }
            }
            // `Dolphin.ItemGoal.drop` (`Dolphin`) and `dropItem`'s
            // slot clear (`Dolphin`): the hand stack leaves the mob
            // as an item entity the mob threw, with `setPickUpDelay(40)` and
            // `setThrower(dolphin)`.
            AiAction::DropMainHandItem { pos, vel } => {
                if server.listens(beichen_state::hooks::EventKind::EntityDropItem) && server.has_game() {
                    let Some(stack) = server.entity_of(eid).and_then(|e| match &e.data {
                        EntData::Mob(m) => Some(m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone()),
                        _ => None,
                    }).filter(|s| !s.is_empty()) else { continue };
                    if !beichen_gameplay_world::entity_events::allowed(server,
                        beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &stack })
                    {
                        continue;
                    }
                }
                let level = server.entity_level(eid);
                let Some(e) = server.entity_of_mut(eid) else { continue };
                let thrower = e.uuid;
                let EntData::Mob(mob) = &mut e.data else { continue };
                let slot = beichen_player::entity::living::SLOT_MAINHAND;
                if mob.living.equipment[slot].is_empty() {
                    continue;
                }
                let stack = std::mem::replace(
                    &mut mob.living.equipment[slot],
                    beichen_player::entity::living::empty_stack(),
                );
                broadcast_mob_equipment(server, eid);
                let Some(item_eid) = crate::entities::spawn_item_entity_exact_with_delay(
                    server, level, pos, vel, stack, 40,
                ) else {
                    continue;
                };
                if let Some(item) = server.entity_of_mut(item_eid) {
                    if let EntData::Item { thrower: t, .. } = &mut item.data {
                        *t = Some(thrower);
                    }
                }
            }
            // `Level.removeBlock(pos, false)` — `BreakDoorGoal`,
            // `RemoveBlockGoal` (no drops, no breaker attribution).
            AiAction::BreakBlock(pos) => {
                let level = server.entity_level(eid);
                server.destroy_block(level, pos, false, None);
            }
            // `DoorBlock.setOpen` — `DoorInteractGoal.setOpen`.
            AiAction::SetDoorOpen { pos, open } => {
                let level = server.entity_level(eid);
                set_door_open(server, level, pos, open, Some(eid));
            }
            AiAction::EndermanSetBeingStaredAt => enderman::set_being_stared_at(server, eid),
            // `Mob.swingForAttack(MAIN_HAND)` (`Mob`, 26.3) →
            // `LivingEntity.swing(hand, animation, false)`
            // (`LivingEntity`): 26.3 replaced the
            // `broadcastEntityEvent(0)` swing byte with
            // `ClientboundSwingAnimationPacket(entity, hand, animation)`,
            // where the animation comes from the held stack's
            // `swing_animation` component and defaults to `WHACK` 6
            // (`ItemStack.getAttackAnimation`, `ItemStack`;
            // `SwingAnimation.DEFAULT`).
            AiAction::Swing => {
                let anim = held_swing_animation(server, eid);
                swing_animation_packet(server, eid, 0, anim);
            }
            // `Creeper.setSwellDir(int)` — `SwellGoal.tick`.
            AiAction::SetSwellDir(dir) => {
                creeper::set_swell_dir(server, eid, dir);
            }
            // `Witch.performRangedAttack` — the potion throw.
            AiAction::ThrowPotion { target } => witch::throw_potion(server, eid, target),
            // `EndermanTakeBlockGoal` — pick the block up (`Enderman`).
            AiAction::EndermanPickUp(pos) => enderman::pick_up_block(server, eid, pos),
            // `EndermanLeaveBlockGoal` — place the carried block
            // (`Enderman`).
            AiAction::EndermanPlace(pos) => enderman::place_block(server, eid, pos),
            // `Silverfish.SilverfishMergeWithStoneGoal` — become infested.
            AiAction::MergeWithStone(pos) => silverfish::merge_with_stone(server, eid, pos),
            // `Silverfish.SilverfishWakeUpFriendsGoal` — break the infested
            // block and let its silverfish out.
            AiAction::DestroyInfested(pos) => silverfish::destroy_infested(server, eid, pos),
            // `Phantom` swoop bite + level event `1039`.
            AiAction::PhantomAttack { target } => {
                phantom::sweep_attack(server, eid, target);
            }
            // `Entity.playSound(name, volume, pitch)` from a goal tick — the
            // entity's own `getSoundSource()` (`Entity`).
            AiAction::MobSound { name, volume, pitch } => {
                let pos = server
                    .entity_of(eid)
                    .map(|e| e.feet_pos())
                    .unwrap_or_default();
                let source = entities::entity_sound_source(server, eid);
                broadcast_sound(server, server.entity_level(eid), name, pos, source, volume, pitch);
            }
            // `Warden.setPose` and the `hasPose(from)` clear of the brain's
            // `Emerging`/`Roar`/`Sniffing` stop arms.
            AiAction::WardenSetPose(pose) => warden::set_warden_pose(server, eid, pose),
            AiAction::WardenClearPose { from } => warden::clear_warden_pose(server, eid, from),
            // `Fox.setFlag` and `Fox.clearStates` (`Fox`).
            AiAction::FoxSetFlag { flag, value } => fox::set_flag(server, eid, flag, value),
            AiAction::FoxClearStates => fox::clear_states(server, eid),
            AiAction::FoxClearStatesOf { eid: other } => fox::clear_states(server, other),
            // `Fox.FoxEatBerriesGoal.onReachedTarget` (`Fox`).
            AiAction::FoxPickSweetBerries { pos } => fox::pick_sweet_berries(server, eid, pos),
            AiAction::FoxPickGlowBerry { pos } => fox::pick_glow_berry(server, eid, pos),
            // `Entity.remove(DISCARDED)` (`Digging.stop`); a no-op once gone.
            AiAction::Discard => {
                if server.entity_of(eid).is_some() {
                    entities::remove_entity(server, eid);
                }
            }
            // `LivingEntity.unRide()` (`ForceUnmount.start`).
            AiAction::UnRide => beichen_gameplay_world::passengers::dismount(server, eid),
            // `Warden.increaseAngerAt` (`Roar.start`).
            AiAction::WardenIncreaseAnger { target, amount, play_sound } => {
                warden::increase_anger_at(server, eid, Some(target), amount, play_sound);
            }
            // `Sniffing.stop`'s `NEAREST_ATTACKABLE` arm (`Sniffing`).
            AiAction::WardenSniffEnd { target, set_disturbance } => {
                warden::sniff_end(server, eid, target, set_disturbance);
            }
            // `WardenAi.onTargetInvalid` → `Warden.clearAnger(target)` (`WardenAi`).
            AiAction::WardenClearAnger { target } => warden::clear_anger(server, eid, target),
            // `SonicBoom.tick`'s hit (`SonicBoom`).
            AiAction::WardenSonicBoomHit { target } => warden::sonic_boom_hit(server, eid, target),
            // `ServerLevel.levelEvent(event, pos, data)` from a goal tick.
            // Every goal-emitted level event is guarded by `!isSilent()` in
            // vanilla (`Phantom`, `Blaze`).
            AiAction::LevelEvent { event, pos, data } => {
                if server.entity_of(eid).is_some_and(|e| e.silent) {
                    continue;
                }
                let level = server.entity_level(eid);
                entities::broadcast_level_event(server, level, event, pos, data);
            }
            // `BreedGoal.breed` → `Animal.spawnChildFromBreeding`
            // (`BreedGoal`).
            AiAction::Breed { partner } => {
                interact::spawn_child_from_breeding(server, eid, partner);
            }
            // `EatBlockGoal.tick`'s block write + `Mob.ate()`
            // (`EatBlockGoal`): the block change is MOB_GRIEFING
            // gated, `ate()` is not.
            AiAction::EatBlock { pos, grass_to_dirt } => {
                eat_block(server, eid, pos, grass_to_dirt);
            }
            // `Level.broadcastEntityEvent` (eat animation 10, rabbit jump 1,
            // squid tentacle 19, …).
            AiAction::EntityEvent(id) => {
                broadcast_entity_event(server, eid, id);
            }
            // `Chicken.aiStep`'s egg (`Chicken`).
            AiAction::LayEgg => {
                farm::lay_egg(server, eid);
            }
            // `BlazeAttackGoal` → `Blaze.setCharged` (`Blaze`).
            AiAction::BlazeCharged(value) => nether::set_charged(server, eid, value),
            // `BlazeAttackGoal`'s volley shot (`Blaze`).
            AiAction::ShootSmallFireball { dir } => nether::shoot_small_fireball(server, eid, dir),
            // `Ghast.setCharging` (`Ghast`).
            AiAction::GhastCharging(value) => ghast::set_charging(server, eid, value),
            // `GhastShootFireballGoal`'s shot (`Ghast`).
            AiAction::ShootLargeFireball { dir, view } => {
                ghast::shoot_large_fireball(server, eid, dir, view)
            }
            // `Piglin.setChargingCrossbow` (`Piglin`).
            AiAction::SetChargingCrossbow(value) => {
                let name = server
                    .entity_of(eid)
                    .map(|e| match &e.data {
                        EntData::Mob(m) => m.type_name(),
                        _ => "",
                    })
                    .unwrap_or("");
                match name {
                    "minecraft:pillager" => illager::set_charging_crossbow(server, eid, value),
                    // `Piglin.setChargingCrossbow` (`Piglin`).
                    _ => piglin::set_charging_crossbow(server, eid, value),
                }
            }
            // `Piglin.setDancing` (`Piglin`).
            AiAction::SetDancing(value) => piglin::set_dancing(server, eid, value),
            // The bee hive actions: `Bee.setHivePos`, `BeehiveBlockEntity.addOccupant`
            // (`BeehiveBlockEntity`), `BeeLocateHiveGoal.start`, `Bee.dropHive`.
            AiAction::SetBeeHivePos(_)
            | AiAction::BeeEnterHive { .. }
            | AiAction::BeeLocateHive
            | AiAction::BeeDropHive { .. }
            | AiAction::BeeSetFlower(_)
            | AiAction::BeeFlowerCooldown(_)
            | AiAction::BeeSetHasNectar(_)
            | AiAction::BeeResetTicksWithoutNectar
            | AiAction::BeeCropGrown
            | AiAction::SetBlockState { .. } => bee::apply_action(server, eid, action),
            // `ShoulderRidingEntity.setEntityOnShoulder` from `LandOnOwnersShoulderGoal.tick`.
            AiAction::LandOnOwnerShoulder => {
                crate::shoulder::land_on_shoulder(server, eid);
            }
            // The shared tamable actions (`TamableAnimal`, the pet goals in `pets`).
            AiAction::SetPetSittingPose(_)
            | AiAction::SetPetInterested(_)
            | AiAction::PetTeleportToOwner => pets::apply_action(server, eid, action),
            // The cat's pose and owner-bed actions (`Cat`, `CatRelaxOnOwnerGoal`, `CatLieOnBedGoal`).
            AiAction::SetCatLying(_)
            | AiAction::SetCatRelaxed(_)
            | AiAction::SetCatSittingPose(_)
            | AiAction::CatMorningGift { .. } => cat::apply_action(server, eid, action),
            // --- M5 illager / guardian / shulker / snow golem --------------
            // `SpellcasterIllager.setIsCastingSpell`.
            AiAction::SetSpellCasting { spell } => illager::set_spell_casting(server, eid, spell),
            // `EvokerAttackSpellGoal.createSpellEntity` (`Evoker`).
            AiAction::SummonFangs { x, y, z, angle, delay } => {
                illager::summon_fangs(server, eid, x, y, z, angle, delay);
            }
            // `EvokerSummonSpellGoal.performSpellCasting` (`Evoker`).
            AiAction::SummonVex { x, y, z } => illager::summon_vex(server, eid, x, y, z),
            // `Vex.setIsCharging` (`Vex`).
            AiAction::SetVexCharging(value) => illager::set_vex_charging(server, eid, value),
            // `EvokerWololoSpellGoal.performSpellCasting` (`Evoker`).
            AiAction::WololoSheep { target } => illager::wololo_sheep(server, target),
            // `LivingEntity.addEffect` from a goal tick (illusioner spells).
            AiAction::AddEffect { target, effect, duration, amplifier } => {
                if let Some(def) = mc_rules::effects::MobEffect::from_name(effect) {
                    let victim = target.unwrap_or(eid);
                    crate::mobs::apply_effect_to(
                        server,
                        victim,
                        mc_rules::effects::MobEffectInstance {
                            effect: def.id,
                            duration,
                            amplifier,
                            ambient: false,
                            visible: true,
                            show_icon: true,
                            hidden: Vec::new(),
                        },
                    );
                }
            }
            // `Raider.HoldGroundAttackGoal`'s shout (`Raider`).
            AiAction::RaiderShout { target, aggressive } => {
                illager::raider_shout(server, eid, target, aggressive);
            }
            // `LongDistancePatrolGoal`'s companion broadcast
            // (`PatrollingMonster`).
            AiAction::SetPatrolTargetNearby { pos } => {
                illager::set_patrol_target_nearby(server, eid, pos);
            }
            // `SnowGolem.performRangedAttack` (`SnowGolem`); the
            // frostbite's ranged goal rides the same action channel
            // and resolves to its ice-ball throw by mob type.
            AiAction::ThrowSnowball { target } => {
                if server.entity_of(eid).is_some_and(|e| {
                    matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:frostbite")
                }) {
                    frostbite::throw_ice_ball(server, eid, target)
                } else {
                    snowgolem::throw_snowball(server, eid, target)
                }
            }
            // `Llama.performRangedAttack` → `Llama.spit` (`Llama`).
            AiAction::SpitAt { target } => horse::spit_at(server, eid, target),
            // Guardian laser / shulker lid + bullet.
            AiAction::SetGuardianAttackTarget(_) | AiAction::GuardianAttack { .. } => {
                guardian::apply_action(server, eid, action);
            }
            AiAction::SetShulkerPeek(_) | AiAction::ShootShulkerBullet { .. } => {
                shulker::apply_action(server, eid, action);
            }
            // `PiglinAi.stopHoldingOffHandItem` (`PiglinAi`).
            AiAction::PiglinStopHoldingOffHand { bartering } => {
                piglin::stop_holding_off_hand(server, eid, bartering)
            }
            // `AbstractPiglin.finishConversion` / `Hoglin.finishConversion`.
            AiAction::ConvertTo { name, keep_equipment, preserve_can_pick_up_loot, nausea_ticks } => {
                convert_mob(server, eid, name, keep_equipment, preserve_can_pick_up_loot, nausea_ticks)
            }
            // `Raider.setCelebrating` — `DATA_IS_CELEBRATING` (metadata 16).
            AiAction::SetCelebrating(value) => {
                if let Some(e) = server.entity_of_mut(eid) {
                    let EntData::Mob(mob) = &mut e.data else { continue };
                    if let Some(r) = crate::raids::raider_mut(mob) {
                        r.celebrating = value;
                    }
                    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                        16,
                        mc_protocol::metadata::EntityDataValue::Boolean(value),
                    ));
                }
            }
            // `Raider.pickUpItem`'s raid-leader arm (`Raider`).
            AiAction::PickUpRaidBanner { item } => {
                crate::raids::pick_up_raid_banner(server, eid, item);
            }
            // `PathfindToRaidGoal.recruitNearby` (`PathfindToRaidGoal`).
            AiAction::RecruitRaidNearby => {
                crate::raids::recruit_raid_nearby(server, eid);
            }
            // `UseBonemeal.tick` → `BoneMealItem.growCrop` (`UseBonemeal`)
            // plus the `levelEvent(1505, pos, 15)` growth particles.
            AiAction::GrowCropWithBonemeal { pos } => {
                let level = server.entity_level(eid);
                if beichen_gameplay_world::bonemeal::grow_crop(server, level, pos) {
                    villagers::consume_bone_meal(server, eid);
                    server.effects_mut().push_level_event(level, 1505, pos, 15, None);
                }
            }
            // `TradeWithVillager.tick`'s food/seed/goods hand-out
            // (`TradeWithVillager`).
            AiAction::VillagerTradeItems { target } => {
                villagers::trade_items(server, eid, target);
            }
            // `HarvestFarmland.tick`'s reap arm (`HarvestFarmland`).
            AiAction::HarvestCrop { pos } => {
                villagers::harvest_crop(server, eid, pos);
            }
            // `HarvestFarmland.tick`'s replant arm (`HarvestFarmland`).
            AiAction::ReplantCrop { pos } => {
                villagers::replant_crop(server, eid, pos);
            }
            // PreRaid `RingBell` (`RingBell`).
            AiAction::RingBell { pos } => {
                let level = server.entity_level(eid);
                villagers::ring_bell(server, level, pos);
            }
            // `Villager.releasePoi` from `SetWalkTargetFromBlockMemory`
            // (`SetWalkTargetFromBlockMemory`).
            AiAction::ReleasePoi { memory, pos } => {
                villagers::release_brain_poi(server, eid, memory, pos);
            }
            // `ShowTradesToPlayer.displayAsHeldItem` / `clearHeldItem`.
            AiAction::ShowTradeOffer { index } => {
                villagers::show_trade_offer(server, eid, index);
            }
            AiAction::ClearShownTrade => {
                villagers::clear_shown_trade(server, eid);
            }
            // `BehaviorUtils.lockGazeAndWalkToEachOther`'s partner half.
            AiAction::LockGazeAndWalk { other, speed, close } => {
                villagers::lock_gaze_and_walk(server, eid, other, speed, close);
            }
            // `GiveGiftToHero.throwGift` (`GiveGiftToHero`).
            AiAction::GiveGift { player, table } => {
                crate::raids::give_gift(server, eid, player, table);
            }
            // Shared `makeSound` action: villager celebration or raider patrol ambient.
            AiAction::MobSoundVoice { name } => {
                // `AbstractVillager.playCelebrateSound` (`AbstractVillager`) and
                // `Raider.HoldGroundAttackGoal.tick` (`Raider`) both call
                // `LivingEntity.makeSound`: the mob's volume, its own `getVoicePitch` draw and
                // `Entity.playSound`'s silent gate (`LivingEntity`,
                // `Entity`).
                make_sound(server, eid, name);
            }
            // `CelebrateVillagersSurvivedRaid.tick`'s firework
            // (`CelebrateVillagersSurvivedRaid`).
            AiAction::SpawnFirework { color, flight } => {
                villagers::spawn_celebrate_firework(server, eid, color, flight);
            }
        }
    }
}

/// `Mob.convertTo` (`Mob`):
/// replace the mob body and its client-side entity together. The port retains
/// the server eid; `replace_mob_body` unpairs the old client type first.
/// `keep_equipment` / `preserve_can_pick_up_loot` are the caller's `ConversionParams.single(this, keep, preserve)`.
pub fn convert_mob(
    server: &mut beichen_state::ServerState,
    eid: i32,
    name: &str,
    keep_equipment: bool,
    preserve_can_pick_up_loot: bool,
    nausea_ticks: i32,
) {
    convert_mob_then(server, eid, name, keep_equipment, preserve_can_pick_up_loot, nausea_ticks, |_, _| {});
}

/// The part of `ConversionType.SINGLE` / `convertCommon` (`ConversionType`) that lives in the mob body,
/// read off the old body before it is replaced.
pub(crate) struct ConversionCarry {
    equipment: beichen_player::entity::living::LazyEquipment,
    drop_chances: [f32; 8],
    can_pick_up_loot: bool,
    absorption: f32,
    fall_distance: f64,
    hurt_time: i32,
    effects: Vec<mc_rules::effects::MobEffectInstance>,
    baby: bool,
    ageable: bool,
    age: i32,
    forced_age: i32,
    forced_age_timer: i32,
    angry_at: Option<mc_ai::brain::MemoryValue>,
    can_break_doors: bool,
}

impl ConversionCarry {
    fn of(mob: &MobData) -> Self {
        ConversionCarry {
            equipment: mob.living.equipment.clone(),
            drop_chances: mob.living.drop_chances,
            can_pick_up_loot: mob.can_pick_up_loot,
            absorption: mob.living.absorption,
            fall_distance: mob.living.fall_distance,
            hurt_time: mob.living.hurt_time,
            effects: mob.living.effects.values().cloned().collect(),
            baby: mob_is_baby_vanilla(mob),
            ageable: mob.is_ageable(),
            age: mob.age,
            forced_age: mob.forced_age,
            forced_age_timer: mob.forced_age_timer,
            angry_at: mob.ai.brain.as_ref().and_then(|b| b.get(mc_ai::brain::MemoryModuleType::AngryAt).cloned()),
            can_break_doors: matches!(mob.variant, MobVariant::Zombie { can_break_doors: true, .. }),
        }
    }

    /// Writes the carried state onto the fresh body (`ConversionType`, `convertCommon`). The effects need
    /// the server (attribute modifiers, client data) and are re-added by the caller afterwards.
    fn apply(self, to: &mut MobData, keep_equipment: bool, preserve_can_pick_up_loot: bool) -> Vec<mc_rules::effects::MobEffectInstance> {
        if keep_equipment && !self.equipment.is_unallocated() {
            // `to.setItemSlot(slot, copyAndClear())` + `to.setDropChance(slot, from.getDropChances().byEquipment(slot))`
            // for every non-empty slot.
            for (slot, stack) in self.equipment.iter().enumerate() {
                if !stack.is_empty() {
                    to.living.equipment.set_slot(slot, stack.clone());
                    to.living.drop_chances[slot] = self.drop_chances[slot];
                }
            }
        }
        to.living.fall_distance = self.fall_distance;
        to.living.hurt_time = self.hurt_time;
        to.living.absorption = self.absorption;
        // `if (from.isBaby()) to.setBaby(true)`, then the ageable age copy.
        if self.baby {
            set_baby_on_conversion(to);
        }
        if self.ageable && to.is_ageable() {
            to.age = self.age;
            to.forced_age = self.forced_age;
            to.forced_age_timer = self.forced_age_timer;
        }
        if let (Some(value), Some(brain)) = (self.angry_at, to.ai.brain.as_mut()) {
            brain.set(mc_ai::brain::MemoryModuleType::AngryAt, value);
        }
        if preserve_can_pick_up_loot {
            to.can_pick_up_loot = self.can_pick_up_loot;
        }
        // `if (from instanceof Zombie fromZombie && fromZombie.canBreakDoors() && to instanceof Zombie toZombie)`.
        if self.can_break_doors
            && matches!(
                to.variant,
                MobVariant::Zombie { .. }
                    | MobVariant::Husk { .. }
                    | MobVariant::Drowned { .. }
                    | MobVariant::ZombieVillager { .. }
                    | MobVariant::ZombifiedPiglin { .. }
            )
        {
            zombie::set_can_break_doors(to, true);
        }
        self.effects
    }
}

/// `Zoglin.setBaby` (`Zoglin`): a baby also gets `ATTACK_DAMAGE` base 0.5 (server side only).
pub fn set_zoglin_baby_attack_damage(mob: &mut MobData) {
    mob.living.attributes.ensure(&mc_rules::attributes::ATTACK_DAMAGE).set_base_value(0.5);
}

/// `to.setBaby(true)` on a freshly created body: `Zombie.setBaby` (`Zombie`) and `Piglin.setBaby`
/// (`Piglin`) set the synched flag and the transient `minecraft:baby` speed modifier (+0.5 / +0.2),
/// `Zoglin.setBaby` the flag and the 0.5 attack damage, and `AgeableMob.setBaby` is `setAge(-24000)`.
pub(crate) fn set_baby_on_conversion(to: &mut MobData) {
    let ageable = to.is_ageable();
    match &mut to.variant {
        MobVariant::Zombie { baby, .. }
        | MobVariant::Husk { baby }
        | MobVariant::Drowned { baby }
        | MobVariant::ZombieVillager { baby, .. }
        | MobVariant::ZombifiedPiglin { baby, .. } => {
            *baby = true;
            add_baby_speed_modifier(to, 0.5);
        }
        MobVariant::Piglin { baby, .. } => {
            *baby = true;
            add_baby_speed_modifier(to, 0.20000000298023224);
        }
        MobVariant::Zoglin { baby } => {
            *baby = true;
            set_zoglin_baby_attack_damage(to);
        }
        _ if ageable => to.age = -24000,
        _ => {}
    }
}

/// [`convert_mob`] with `finish` run on the converted body before its equipment is sent: the `convertTo`
/// callback (`Pig.thunderHit`'s `populateDefaultEquipmentSlots` and `setPersistenceRequired`, `Pig`).
/// `keep_equipment` / `preserve_can_pick_up_loot` are `ConversionParams.keepEquipment` / `preserveCanPickUpLoot`.
pub fn convert_mob_then(
    server: &mut beichen_state::ServerState,
    eid: i32,
    name: &str,
    keep_equipment: bool,
    preserve_can_pick_up_loot: bool,
    nausea_ticks: i32,
    finish: impl FnOnce(&mut beichen_state::ServerState, i32),
) -> Vec<i32> {
    convert_mob_then_impl(server, eid, name, keep_equipment, preserve_can_pick_up_loot, nausea_ticks, true, finish)
}

/// [`convert_mob_then`] with the preserved-drop spawn switched off: a
/// conversion whose non-kept equipment is discarded instead of dropped as
/// items (the lightning-struck pig, below) spawns no guaranteed-drop items.
fn convert_mob_then_impl(
    server: &mut beichen_state::ServerState,
    eid: i32,
    name: &str,
    keep_equipment: bool,
    preserve_can_pick_up_loot: bool,
    nausea_ticks: i32,
    drop_preserved_equipment: bool,
    finish: impl FnOnce(&mut beichen_state::ServerState, i32),
) -> Vec<i32> {
    // Snapshot what survives the conversion (position/rotation/velocity live
    // on the store entity; equipment and the AI path state are copied).
    let Some(carry) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => Some(ConversionCarry::of(mob)),
        _ => None,
    }) else {
        return Vec::new();
    };
    let Some(mut converted) = MobData::new(name) else { return Vec::new() };
    // `Mob` constructor → `registerGoals` for the converted type.
    register_goals(server, &mut converted);
    let preserved_drops: Vec<ItemStack> = if !keep_equipment && drop_preserved_equipment {
        carry
            .equipment
            .iter()
            .enumerate()
            .filter(|(slot, s)| !s.is_empty() && carry.drop_chances[*slot] > 1.0)
            .map(|(_, s)| s.clone())
            .collect()
    } else {
        Vec::new()
    };
    let effects = carry.apply(&mut converted, keep_equipment, preserve_can_pick_up_loot);
    if !replace_mob_body(server, eid, converted) {
        return Vec::new();
    }
    let mut dropped_eids = Vec::with_capacity(preserved_drops.len());
    for stack in preserved_drops {
        if let Some(item_eid) = entities::spawn_at_location(server, eid, stack) {
            dropped_eids.push(item_eid);
        }
    }
    // `for (MobEffectInstance effect : from.getActiveEffects()) to.addEffect(new MobEffectInstance(effect))`
    // (`ConversionType`).
    for inst in effects {
        apply_effect_mob(server, eid, inst);
    }
    // `zombified.addEffect(new MobEffectInstance(MobEffects.NAUSEA, 200, 0))`.
    if nausea_ticks > 0 {
        if let Some(nausea) = mc_rules::effects::MobEffect::from_name("minecraft:nausea") {
            let inst = mc_rules::effects::MobEffectInstance::new(nausea, nausea_ticks);
            apply_effect_mob(server, eid, inst);
        }
    }
    // `finish` writes state (zombie villager type/profession/level, rolled
    // weapons, persistence) after `retrack_type` already re-paired the new
    // body, so whatever it changes is resent as one diff.
    let before_finish = MobSyncSnapshot::capture(server, eid);
    finish(server, eid);
    match before_finish {
        Some(before) => sync_mob_since(server, eid, &before),
        None => broadcast_mob_equipment(server, eid),
    }
    dropped_eids
}

/// `Pig.thunderHit` (`Pig`): off PEACEFUL the pig becomes a
/// zombified piglin in place, `convertTo(ZOMBIFIED_PIGLIN, ConversionParams.single(this, false, true))`. The callback
/// rolls the golden weapon (`ZombifiedPiglin.populateDefaultEquipmentSlots`, `ZombifiedPiglin`: a golden
/// spear one time in 20, else a golden sword) and makes the body persistent. Returns `false` when no conversion
/// happens; the caller then hurts the struck pig as `super.thunderHit` does. The pig's non-kept
/// equipment is discarded, not dropped: vanilla never shows a saddle item entity after the strike
/// (checked at every tick from the strike on, dry or submerged), so this conversion spawns no
/// preserved drops — and needs no drop-invulnerability window against the bolt's later passes.
pub fn pig_thunder_hit(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    if crate::spawning::difficulty_is_peaceful(server) || MobData::new("minecraft:zombified_piglin").is_none() {
        return false;
    }
    convert_mob_then_impl(server, eid, "minecraft:zombified_piglin", false, true, 0, false, |server, eid| {
        let spear = server.entity_random(eid).is_some_and(|r| r.next_int(20) == 0);
        let weapon = if spear { "minecraft:golden_spear" } else { "minecraft:golden_sword" };
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        if let Some(stack) = equipment::stack_of(weapon) {
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = stack;
        }
        mob.persistence_required = true;
    });
    matches!(server.entity_of(eid).map(|e| &e.data), Some(EntData::Mob(m)) if m.type_name() == "minecraft:zombified_piglin")
}

/// `MushroomCow.thunderHit` (`MushroomCow`): a bolt that is not yet
/// `lastLightningBoltUUID` flips the mooshroom red↔brown and plays `MOOSHROOM_CONVERT` at volume 2. The override never
/// calls `super`, so the struck cow takes no hurt. The variant reaches the client as `DATA_TYPE` (18).
pub fn mooshroom_thunder_hit(server: &mut beichen_state::ServerState, eid: i32, bolt: uuid::Uuid) {
    let mut change: Option<i32> = None;
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::Mooshroom { variant, last_lightning_bolt, .. } = &mut mob.variant {
                if *last_lightning_bolt != Some(bolt) {
                    *variant = if *variant == 1 { 0 } else { 1 };
                    *last_lightning_bolt = Some(bolt);
                    change = Some(i32::from(*variant));
                }
            }
        }
        if let Some(v) = change {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(18, mc_protocol::metadata::EntityDataValue::Int(v)));
        }
    }
    if change.is_some() {
        let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
        broadcast_sound(server, server.entity_level(eid), "minecraft:entity.mooshroom.convert", pos, SoundSource::Neutral, 2.0, 1.0);
    }
}

/// `Mob.convertTo` (`Mob`) and
/// `ConversionType.SINGLE` (`ConversionType`):
/// the only in-place mob-type replacement. Retaining the server eid avoids
/// invalidating the active AI/death dispatch and plugin-held references; clients
/// still discard the old entity before receiving the new type's pairing bundle.
pub(crate) fn replace_mob_body(server: &mut beichen_state::ServerState, eid: i32, mut converted: MobData) -> bool {
    let tracked_type = server.players().tracker.tracked.get(&eid).map(|t| t.entity_type);
    // SINGLE transfers only the first passenger; discarding the old entity
    // stops every other rider (`ConversionType`).
    if let Some(e) = server.entity_of(eid)
        && e.passengers.len() > 1
    {
        let remaining = e.passengers[1..].to_vec();
        for rider in remaining {
            beichen_gameplay_world::passengers::detach(server, rider);
        }
    }
    {
        let Some(e) = server.entity_of_mut(eid) else { return false };
        let feet = e.feet_pos();
        let EntData::Mob(old) = &mut e.data else { return false };
        debug_assert_eq!(tracked_type, Some(old.type_id() as i32), "untracked mob type replacement");
        // SINGLE transfers the leash as well as the passenger/vehicle links,
        // which live on the store row and therefore already survive.
        converted.leash = old.leash.take();
        converted.no_ai = old.no_ai;
        converted.persistence_required |= old.persistence_required;
        converted.left_handed = old.left_handed;
        **old = converted;
        e.kind = beichen_player::entity::store::EntityKind::Mob(old.type_id());
        // The store holds centres; vanilla copyPosition preserves the feet.
        e.pos = e.feet_to_center(feet);
        // Pending writes belong to the OLD serializer layout (e.g. curing's
        // boolean slot 19, now villager data). Pairing takes a fresh snapshot.
        e.meta_dirty.clear();
        e.meta_rev = e.meta_rev.wrapping_add(1);
    }
    forget_converted_entity(server, eid);
    crate::entities::retrack_type(server, eid);
    true
}

/// Drop one entity id from a brain's memories: single-entity memories
/// (`ATTACK_TARGET`, `HURT_BY_ENTITY`, `ANGRY_AT`, `AVOID_TARGET`,
/// `BREED_TARGET`, entity look/walk targets, …) are erased; entity lists
/// (`NEAREST_LIVING_ENTITIES`, `NEAREST_VISIBLE_*`) lose the id.
pub(crate) fn brain_forget_entity(brain: &mut mc_ai::brain::Brain, id: i32) {
    let mut erase: Vec<MemoryModuleType> = Vec::new();
    for (ty, slot) in brain.memories.iter_mut() {
        let Some(value) = slot.value.as_mut() else { continue };
        match value {
            MemoryValue::Entity(x) if *x == id => erase.push(*ty),
            MemoryValue::LookTarget(t) if t.entity_id == Some(id) => erase.push(*ty),
            MemoryValue::WalkTarget(w) if w.target.entity_id == Some(id) => erase.push(*ty),
            MemoryValue::EntityList(list) => list.retain(|x| *x != id),
            MemoryValue::NearestVisible(n) => n.ids.retain(|x| *x != id),
            _ => {}
        }
    }
    for ty in erase {
        brain.erase(ty);
    }
}

/// `Mob.convertTo` discards the old entity and adds a NEW one, so every
/// reference the rest of the level held to the old body dies with it: mobs
/// lose it as their target / attacker / last victim / brain memory / anger
/// target, wither heads stop aiming at it, wardens forget it as a suspect,
/// fishing hooks unhook, and spectators riding its camera snap back.
///
/// This port converts in place (same `eid`, same `uuid`), so without this
/// pass a zombie chasing a villager keeps attacking the zombie villager the
/// villager just became, the zombie villager's `HurtByTargetGoal` answers and
/// `alertOthers` drags the whole zombie family into the fight (and iron golems
/// keep killing freshly cured villagers).
///
/// One pass over the level's entities plus the online players, only on a
/// conversion (never per tick).
pub(crate) fn forget_converted_entity(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, uuid)) = server.entity_of(eid).map(|e| (e.level, e.uuid)) else { return };
    // Mobs targeting the old body go through the full `setTarget(null)` path
    // (enderman creepy/stared flags, fox defence, …).
    let targeting: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|o| o.eid != eid)
        .filter(|o| matches!(&o.data, EntData::Mob(m) if m.ai.state.target.as_ref().is_some_and(|t| t.id == eid)))
        .map(|o| o.eid)
        .collect();
    for other in targeting {
        set_mob_target(server, other, None);
    }
    let mut wardens: Vec<i32> = Vec::new();
    for other in server.level_mut(level).entities.iter_mut() {
        if other.eid == eid {
            continue;
        }
        match &mut other.data {
            EntData::Mob(mob) => {
                let st = &mut mob.ai.state;
                if st.target.as_ref().is_some_and(|t| t.id == eid) {
                    st.target = None;
                }
                if st.last_hurt_by_mob.as_ref().is_some_and(|t| t.id == eid) {
                    st.last_hurt_by_mob = None;
                }
                if st.last_hurt_mob.as_ref().is_some_and(|t| t.id == eid) {
                    st.last_hurt_mob = None;
                }
                if mob.living.last_hurt_mob.is_some_and(|(id, _)| id == eid) {
                    mob.living.last_hurt_mob = None;
                }
                if mob.living.last_hurt_by_mob_uuid == Some(uuid) {
                    mob.living.last_hurt_by_mob_uuid = None;
                    mob.living.last_hurt_by_mob_ticks = 0;
                }
                if let Some(brain) = mob.ai.brain.as_mut() {
                    brain_forget_entity(brain, eid);
                }
                let mut wither_meta: [Option<u8>; 3] = [None; 3];
                match &mut mob.variant {
                    MobVariant::Bee { anger_target, angry_at, .. }
                    | MobVariant::Wolf { anger_target, angry_at, .. }
                    | MobVariant::Enderman { anger_target, angry_at, .. }
                    | MobVariant::IronGolem { anger_target, angry_at, .. } => {
                        if *anger_target == Some(eid) {
                            *anger_target = None;
                        }
                        if *angry_at == Some(uuid) {
                            *angry_at = None;
                        }
                    }
                    MobVariant::ZombifiedPiglin { anger_target, .. } | MobVariant::PolarBear { anger_target, .. } => {
                        if *anger_target == Some(eid) {
                            *anger_target = None;
                        }
                    }
                    MobVariant::Wither { target_a, target_b, target_c, .. } => {
                        for (i, t) in [target_a, target_b, target_c].into_iter().enumerate() {
                            if *t == eid {
                                *t = 0;
                                wither_meta[i] = Some(16 + i as u8);
                            }
                        }
                    }
                    MobVariant::Warden { .. } => wardens.push(other.eid),
                    _ => {}
                }
                for index in wither_meta.into_iter().flatten() {
                    other.push_meta(mc_protocol::metadata::EntityDataItem::new(
                        index,
                        mc_protocol::metadata::EntityDataValue::Int(0),
                    ));
                }
            }
            EntData::FishingBobber { hooked_in, state, .. } if *hooked_in == Some(eid) => {
                // `FishingHook.tick`: a hooked entity that is gone unhooks the
                // bobber and puts it back in flight.
                *hooked_in = None;
                *state = beichen_player::entity::store::FishHookState::Flying;
                other.push_meta(mc_protocol::metadata::EntityDataItem::new(
                    8,
                    mc_protocol::metadata::EntityDataValue::Int(0),
                ));
            }
            _ => {}
        }
    }
    for warden in wardens {
        crate::mobs::warden::clear_anger(server, warden, eid);
    }
    let mut cameras: Vec<i32> = Vec::new();
    for (pid, p) in server.players_mut().players.iter_mut() {
        if p.last_hurt_by_mob.is_some_and(|(id, _)| id == eid) {
            p.last_hurt_by_mob = None;
        }
        if p.last_hurt_mob.is_some_and(|(id, _)| id == eid) {
            p.last_hurt_mob = None;
        }
        if p.camera == Some(eid) {
            cameras.push(*pid);
        }
    }
    // The client already loses the camera entity with `RemoveEntities`; the
    // spectator goes back to its own view (`setCamera(this)`).
    for pid in cameras {
        beichen_combat::spectator::set_camera(server, pid, None);
    }
}

/// `Mob.aiStep`'s loot pass (`Mob`):
/// `canPickUpLoot() && isAlive() && !dead && MOB_GRIEFING` → every
/// `ItemEntity` inside `getBoundingBox().inflate(ITEM_PICKUP_REACH = (1,0,1))`
/// with no pickup delay that the mob `wantsToPickUp` is picked up.
///
/// The port implements `wantsToPickUp`/`pickUpItem` for the piglin family
/// (`Piglin.pickUpItem` → `PiglinAi.pickUpItem`); other loot-picking types
/// land with their slices.
/// The types whose `wantsToPickUp`/`pickUpItem` is implemented
/// (`Piglin`/`PiglinBrute` → `PiglinAi.pickUpItem`, `SulfurCube` by body item,
/// `Villager` → `InventoryCarrier.pickUpItem`, `Dolphin` → generic
/// `Mob.pickUpItem` into an empty main hand). `Mob.aiStep`'s loot pass runs
/// for EVERY mob every tick, so this list is the pass's cheapest gate:
/// everything else returns before any `dims()`/gamerule/entity work.
pub(crate) const LOOT_PICKERS: [&str; 16] = [
    "minecraft:piglin",
    "minecraft:piglin_brute",
    "minecraft:sulfur_cube",
    "minecraft:villager",
    "minecraft:dolphin",
    "minecraft:fox",
    // The zombie and skeleton families: `Mob.pickUpItem` with `equipItemIfPossible` (`equipment.rs`).
    "minecraft:zombie",
    "minecraft:husk",
    "minecraft:drowned",
    "minecraft:frostbite",
    "minecraft:zombie_villager",
    "minecraft:zombified_piglin",
    "minecraft:skeleton",
    "minecraft:stray",
    "minecraft:bogged",
    "minecraft:wither_skeleton",
];

/// `EntityType.ITEM`'s half extent in every axis — `EntityKind::Item.dims()` is
/// 0.25 x 0.25 (`EntityType` `.sized(0.25F, 0.25F)`), so a box centred on
/// the stored position is `±0.125`.
pub(crate) const ITEM_HALF_W: f64 = 0.125;

/// `Mob.getBoundingBox().inflate(ITEM_PICKUP_REACH)` (`Mob`,
/// `ITEM_PICKUP_REACH = (1, 0, 1)` at `Mob`).
///
/// `getBoundingBox()` is `EntityDimensions.makeBoundingBox`
/// (`EntityDimensions`): `[x ± w/2, y, y + height]`, where `y` is
/// the vanilla entity position — the FEET. This port stores the physics CENTRE
/// (`EntityStore::feet_pos` = `pos.y - h/2`), so the same box in terms of the
/// feet is `[feet, feet + h]`, and the inflation grows x/z by 1 and **y not at
/// all**: a band around `feet` would sit a half height low and reject
/// everything above the mob's middle.
pub(crate) fn pickup_box(feet: Vec3, w: f32, h: f32) -> Aabb {
    let hw = w as f64 * 0.5 + 1.0;
    Aabb::new(
        feet.x - hw,
        feet.y,
        feet.z - hw,
        feet.x + hw,
        feet.y + h as f64,
        feet.z + hw,
    )
}

/// `ItemEntity.getBoundingBox()` from the store's CENTRE position — the same
/// `[feet, feet + 0.25]` box, i.e. `±0.125` around `pos`.
pub(crate) fn item_box(pos: Vec3) -> Aabb {
    Aabb::new(
        pos.x - ITEM_HALF_W,
        pos.y - ITEM_HALF_W,
        pos.z - ITEM_HALF_W,
        pos.x + ITEM_HALF_W,
        pos.y + ITEM_HALF_W,
        pos.z + ITEM_HALF_W,
    )
}

pub(crate) fn mob_pickup_pass(server: &mut beichen_state::ServerState, eid: i32) {
    // Cheapest gate first: this runs for EVERY mob every tick
    // (`Mob.aiStep`'s loot pass), but only four types implement
    // `wantsToPickUp`/`pickUpItem` in the port. Rejecting by type before the
    // `dims()`/gamerule work keeps the pass a single match for the rest.
    if !server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if LOOT_PICKERS.contains(&m.type_name())))
    {
        return;
    }
    let (level, feet, w, h, can_pick, type_name) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let (w, h) = mob.dims();
        let ty = mob.type_name();
        // `Mob.canPickUpLoot()` (`Mob`) vs
        // `SulfurCube.canPickUpLoot` (`SulfurCube`:
        // `!hasBodyItem()`).
        let can_pick = if ty == "minecraft:sulfur_cube" {
            !crate::mobs::sulfur_cube::has_body_item(mob)
        } else {
            mob.can_pick_up_loot
        };
        (e.level, Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z), w, h, can_pick, ty)
    };
    if !can_pick {
        return;
    }
    if !beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    ) {
        return;
    }
    let mob_box = pickup_box(feet, w, h);
    let hw = w as f64 * 0.5 + 1.0;
    // The box query over item entities (`getEntitiesOfClass(ItemEntity, box)`).
    //
    // Vanilla walks `LevelEntityGetter.get(AABB)` (`LevelEntityGetter`)
    // over the section grid, not the whole level, and the old code here did
    // the full store walk: O(loot-capable mobs × entities) per tick, 114 µs of
    // a 1,846 µs tick at 400 mobs + 800 items in this branch's bench.
    // `ItemGrid` is that section grid (built once per level per tick next to
    // the despawn player grid) and visits the candidates in the SAME store
    // order the full scan produced, which is load-bearing: the loop below
    // picks up the first item `wantsToPickUp` accepts.
    let grid = server.level(level).entities.item_grid();
    let mut candidates: Vec<i32> = Vec::new();
    let entities = &server.level(level).entities;
    // `EntitySectionStorage.getEntities(type, bb, …)`
    // (`EntitySectionStorage`) picks the sections whose bounds
    // overlap `bb` and then tests `entity.getBoundingBox().intersects(bb)`
    // per entity (`EntitySection`) — never the entity's anchor
    // point. The grid indexes items by their CENTRE, so the coarse cell walk
    // is grown by the item's half extent on x/z to stay a superset of the
    // exact test; the box test below is the one that decides.
    grid.for_each_in_box(
        (feet.x - hw - ITEM_HALF_W, feet.z - hw - ITEM_HALF_W),
        (feet.x + hw + ITEM_HALF_W, feet.z + hw + ITEM_HALF_W),
        // Keyed by eid, resolved through the store's id map: an index captured
        // at rebuild time can point at a different entity after any
        // swap-remove. An eid the store dropped resolves to `None` and is
        // skipped.
        |eid| entities.by_eid(eid).map(|e| (e.pos.x, e.pos.z)),
        |eid| {
            let Some(e) = entities.by_eid(eid) else { return };
            // `AABB.intersects` (`AABB`), strictly: a box that
            // only touches the mob's box on a face does NOT intersect.
            if mob_box.intersects(&item_box(e.pos)) {
                candidates.push(e.eid);
            }
        },
    );
    for item_eid in candidates {
        let wants = {
            let Some(item_stack) = server.entity_of(item_eid).and_then(|e| match &e.data {
                EntData::Item { stack, .. } => Some(stack.clone()),
                _ => None,
            }) else {
                continue;
            };
            if item_stack.count <= 0 || item_stack.item.0 == 0 {
                continue;
            }
            let delay = server
                .entity_of(item_eid)
                .map(|e| match &e.data {
                    EntData::Item { pickup_delay, .. } => *pickup_delay,
                    _ => 0,
                })
                .unwrap_or(0);
            if delay > 0 {
                continue;
            }
            let Some(e) = server.entity_of(eid) else { continue };
            let is_passenger = e.vehicle.is_some();
            let EntData::Mob(mob) = &e.data else { continue };
            if type_name == "minecraft:sulfur_cube" {
                sulfur_cube::wants_to_pick_up(mob, item_stack.item)
            } else if type_name == "minecraft:villager" {
                villagers::wants_to_pick_up(mob, &item_stack)
            } else if type_name == "minecraft:dolphin" {
                water::dolphin_wants_to_pick_up(mob)
            } else if type_name == "minecraft:fox" {
                fox::wants_to_pick_up(mob, &item_stack)
            } else if equipment::picks_up_equipment(type_name) {
                equipment::wants_to_pick_up(mob, is_passenger, &item_stack)
            } else {
                piglin::wants_to_pick_up_mob(mob, item_stack.item)
            }
        };
        if wants {
            if type_name == "minecraft:sulfur_cube" {
                sulfur_cube::pick_up_item(server, eid, item_eid);
            } else if type_name == "minecraft:villager" {
                villagers::pick_up_item(server, eid, item_eid);
            } else if type_name == "minecraft:dolphin" {
                water::dolphin_pick_up_item(server, eid, item_eid);
            } else if type_name == "minecraft:fox" {
                fox::pick_up_item(server, eid, item_eid);
            } else if equipment::picks_up_equipment(type_name) {
                equipment::pick_up_item(server, eid, item_eid);
            } else {
                piglin::pick_up_item(server, eid, item_eid);
            }
        }
    }
}

/// `ConsumeTarget` over one mob (`ConsumeEffect.apply` on a `LivingEntity`
/// that is not a player). Randomness is the mob's own `Entity.random` stream,
/// `user.getRandom()`.
pub struct MobConsumer<'a> {
    pub server: &'a mut beichen_state::ServerState,
    pub eid: i32,
}

impl MobConsumer<'_> {
    fn with_random<R>(&mut self, f: impl FnOnce(&mut mc_random::GameRng) -> R) -> R {
        entities::with_entity_random(self.server, self.eid, |_, rng| f(rng))
    }
}

impl mc_rules::consumables::ConsumeTarget for MobConsumer<'_> {
    fn next_float(&mut self) -> f32 {
        self.with_random(|rng| rand::Rng::random::<f32>(rng))
    }

    fn add_effect(&mut self, effect: mc_rules::effects::MobEffectInstance) -> bool {
        apply_effect_mob(self.server, self.eid, effect)
    }

    fn remove_effect(&mut self, effect_id: u16) -> bool {
        // Same path as an explicit removal: the effect's attribute entries leave with it
        // (`LivingEntity.onEffectsRemoved`, `LivingEntity`).
        remove_effect_mob(self.server, self.eid, effect_id)
    }

    fn remove_all_effects(&mut self) -> bool {
        // `LivingEntity.removeAllEffects` (`LivingEntity`) clears the map and
        // runs `onEffectsRemoved` for the copies, so every effect's attribute entries leave
        // the map too.
        let ids: Vec<u16> = {
            let Some(e) = self.server.entity_of(self.eid) else { return false };
            let EntData::Mob(mob) = &e.data else { return false };
            mob.living.effects.keys().copied().collect()
        };
        let mut any = false;
        for id in ids {
            any |= remove_effect_mob(self.server, self.eid, id);
        }
        any
    }

    fn teleport_randomly(&mut self, diameter: f32, directional_particles: bool) -> bool {
        // `TeleportRandomlyConsumeEffect.apply` for a mob (`LivingEntity.randomTeleport`).
        let Some((old, min_y, logical_height)) = ({
            let lvl = self.server.entity_level(self.eid);
            self.server.entity_of(self.eid).map(|e| {
                (
                    e.pos,
                    self.server.level(lvl).spec.min_y as f64,
                    self.server.level(lvl).spec.logical_height as f64,
                )
            })
        }) else {
            return false;
        };
        for _ in 0..mc_rules::consumables::TELEPORT_RANDOMLY_ATTEMPTS {
            let target = self.with_random(|rng| {
                mc_rules::consumables::teleport_randomly_attempt(rng, old, diameter, min_y, logical_height)
            });
            // `user.randomTeleport(xx, yy, zz, true,
            // BlockTags.CONSUMABLE_DOES_NOT_TELEPORT_TO)`
            // (`TeleportRandomlyConsumeEffect`, 26.3).
            if random_teleport(
                self.server,
                self.eid,
                target.x,
                target.y,
                target.z,
                true,
                Some("minecraft:consumable_does_not_teleport_to"),
            ) {
                let now = self.server.entity_of(self.eid).map(|e| e.pos).unwrap_or(old);
                let level = self.server.entity_level(self.eid);
                let source = if self.server.entity_of(self.eid).is_some_and(|e| {
                    matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:fox")
                }) {
                    // `user instanceof Fox` → FOX_TELEPORT, NEUTRAL (`TeleportRandomlyConsumeEffect`).
                    ("minecraft:entity.fox.teleport", SoundSource::Neutral)
                } else {
                    ("minecraft:item.chorus_fruit.teleport", SoundSource::Neutral)
                };
                broadcast_sound(self.server, level, source.0, now, source.1, 1.0, 1.0);
                // `if (directionalParticles) level.levelEvent(2017, origin,
                // BlockUtil.clampedPackDifferenceInPosition(origin, target, 127, 127, 127))`
                // (`TeleportRandomlyConsumeEffect`) — the portal burst.
                if directional_particles {
                    let origin = BlockPos::new(old.x.floor() as i32, old.y.floor() as i32, old.z.floor() as i32);
                    let target_pos =
                        BlockPos::new(now.x.floor() as i32, now.y.floor() as i32, now.z.floor() as i32);
                    let packed = clamped_pack_difference_in_position(origin, target_pos, 127);
                    entities::broadcast_level_event(self.server, level, 2017, origin, packed);
                }
                return true;
            }
        }
        false
    }

    fn play_sound(&mut self, sound: &str) -> bool {
        // `level.playSound(null, user.blockPosition(), sound, user.getSoundSource(), 1, 1)`:
        // a mob's `getSoundSource()` is NEUTRAL (`Entity`).
        let Some(pos) = self.server.entity_of(self.eid).map(|e| e.pos) else { return false };
        let centre = beichen_combat::consume::block_center(pos);
        broadcast_sound(self.server, self.server.entity_level(self.eid), sound, centre, SoundSource::Neutral, 1.0, 1.0);
        true
    }
}

/// `LivingEntity.completeUsingItem` (`LivingEntity`) for a
/// mob: `useItem.finishUsingItem(level, this)` — `Consumable.onConsume` runs
/// the consume effects (the potion's `PotionContents`, the milk bucket's
/// `clear_all_effects`; food is a player-only listener,
/// `FoodProperties.onConsume`'s `instanceof Player` guard), then the stack
/// decrements, the `use_remainder` replaces the emptied slot
/// (`ItemStack.applyAfterUseComponentSideEffects` →
/// `UseRemainder.convertIntoRemainder`) and the use state clears.
///
/// The mob half of `handleExtraItemsCreatedOnUse` is a no-op
/// (`LivingEntity`): with a one-item stack the remainder
/// *replaces* the slot instead of dropping beside the mob.
pub(crate) fn finish_using_item_mob(server: &mut beichen_state::ServerState, eid: i32, _hand: mc_ai::Hand) {
    let stack = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone()
    };
    if stack.is_empty() {
        return;
    }
    let item_def = beichen_gameplay_world::items::consumables_parse(&stack);
    // `Consumable.onConsume`: `stack.getAllOfType(ConsumableListener).forEach(
    // … onConsume …)` — `PotionContents` applies its effects to the user
    // (`PotionContents.applyToLivingEntity`), undead invert heal/harm
    // (`isInvertedHealAndHarm`).
    let inverted = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(mob) => mc_data::entity::EntityType::from_name(mob.type_name())
                .map(effects::is_inverted_heal_and_harm)
                .unwrap_or(false),
            _ => false,
        })
        .unwrap_or(false);
    if let Some(contents) = &item_def.potion_contents {
        for action in mc_rules::consumables::drink_actions(
            contents,
            item_def.potion_duration_scale,
            inverted,
        ) {
            match action {
                mc_rules::consumables::PotionAction::Apply(inst) => {
                    apply_effect_mob(server, eid, inst);
                }
                mc_rules::consumables::PotionAction::Instant(out) => {
                    apply_instant_mob(server, eid, out, None);
                }
            }
        }
    }
    // `this.onConsumeEffects.forEach(action -> action.apply(level, stack, user))`
    // — `!level.isClientSide()` only (`Consumable`). Milk's
    // `clear_all_effects` is the only one a mob reaches here.
    if let Some(cons) = &item_def.consumable {
        let mut target = MobConsumer { server, eid };
        mc_rules::consumables::apply_consume_effects(&cons.on_consume_effects, &mut target);
    }
    // `stack.consume(1, user)` (`Consumable.onConsume`) then
    // `applyAfterUseComponentSideEffects`'s `use_remainder` swap
    // (`ItemStack`): with `hasInfiniteMaterials() == false` and
    // `usedStack.getCount() < stackCountBeforeUsing`, the remainder replaces
    // the emptied stack. A mob's `handleExtraItemsCreatedOnUse` is a no-op,
    // so a remainder *and* a leftover stack cannot both exist for count 1.
    let remainder = item_def
        .use_remainder
        .as_deref()
        .and_then(mc_data::item::Item::from_name);
    let (shown, changed) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let before = !mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty();
        let next = match remainder {
            Some(item) => ItemStack { item, count: 1, patch: Default::default() },
            None => beichen_player::entity::living::empty_stack(),
        };
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = next;
        let after = !mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty();
        (after, before || after)
    };
    let _ = shown;
    if changed {
        broadcast_mob_equipment(server, eid);
    }
    // `LivingEntity.completeUsingItem`'s `stopUsingItem()` tail:
    // `setLivingEntityFlag(1, false)` clears only the using bit; bit
    // 2 keeps the hand of this use (`getUsedItemHand`). The hand the
    // action carries is informational now — the stored byte already holds it.
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let changed = mob.living.set_living_entity_flag(1, false);
    let flags = mob.living.living_flags;
    if changed.is_some() {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            8,
            mc_protocol::metadata::EntityDataValue::Byte(flags),
        ));
    }
}

/// The `ItemStack` a goal's [`mc_ai::HeldItem`] names. A potion becomes
/// `minecraft:potion` + `potion_contents = <potion>`
/// (`PotionContents.createItemStack(Items.POTION, Potions.INVISIBILITY)` —
/// `WanderingTrader`).
pub(crate) fn held_item_stack(held: mc_ai::HeldItem) -> ItemStack {
    use mc_protocol::item::{DataComponent, DataComponentPatch, PotionContents};
    match held {
        mc_ai::HeldItem::Empty => beichen_player::entity::living::empty_stack(),
        mc_ai::HeldItem::Item(item) => ItemStack { item, count: 1, patch: DataComponentPatch::default() },
        mc_ai::HeldItem::Potion(potion) => {
            let item = mc_data::item::Item::from_name("minecraft:potion")
                .unwrap_or(mc_data::item::Item::AIR);
            let mut patch = DataComponentPatch::default();
            patch.set_named(
                "potion_contents",
                DataComponent::PotionContents(PotionContents {
                    potion: mc_data::registry::protocol_id("minecraft:potion", potion),
                    custom_color: None,
                    custom_effects: Vec::new(),
                    custom_name: None,
                }),
            );
            ItemStack { item, count: 1, patch }
        }
    }
}

/// Every protocol equipment slot (`EquipmentSlot` ids 0..=7) paired with the
/// living-equipment index it is stored at. The saddle slot (7) is what tells
/// the client a strider/pig/horse is saddled (steering + `MoveVehicle`).
pub(crate) const PROTOCOL_EQUIPMENT_SLOTS: [(mc_protocol::item::EquipmentSlot, usize); 8] = [
    (mc_protocol::item::EquipmentSlot::MainHand, beichen_player::entity::living::SLOT_MAINHAND),
    (mc_protocol::item::EquipmentSlot::OffHand, beichen_player::entity::living::SLOT_OFFHAND),
    (mc_protocol::item::EquipmentSlot::Feet, beichen_player::entity::living::SLOT_FEET),
    (mc_protocol::item::EquipmentSlot::Legs, beichen_player::entity::living::SLOT_LEGS),
    (mc_protocol::item::EquipmentSlot::Chest, beichen_player::entity::living::SLOT_CHEST),
    (mc_protocol::item::EquipmentSlot::Head, beichen_player::entity::living::SLOT_HEAD),
    (mc_protocol::item::EquipmentSlot::Body, beichen_player::entity::living::SLOT_BODY),
    (mc_protocol::item::EquipmentSlot::Saddle, beichen_player::entity::living::SLOT_SADDLE),
];

/// Broadcast the store mob's equipment to its tracking players —
/// `LivingEntity.handleEquipmentChanges` (`LivingEntity`)
/// pushes `ClientboundSetEquipmentPacket` to `sendToTrackingPlayers`.
pub fn broadcast_mob_equipment(server: &mut beichen_state::ServerState, eid: i32) {
    let slots: Vec<(mc_protocol::item::EquipmentSlot, mc_protocol::item::ItemStack)> = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        PROTOCOL_EQUIPMENT_SLOTS
            .iter()
            .map(|(slot, idx)| (*slot, mob.living.equipment[*idx].clone()))
            .collect()
    };
    send_set_equipment(server, eid, slots);
}

/// What a client paired with a mob currently believes about it: its synched
/// metadata and all 8 equipment slots. Taken before a post-pairing mutation
/// (spawn finalization, breeding, conversion finish, hatching) so
/// [`sync_mob_since`] sends only what actually changed.
pub struct MobSyncSnapshot {
    meta: Vec<mc_protocol::metadata::EntityDataItem>,
    equipment: [ItemStack; 8],
}

impl MobSyncSnapshot {
    pub fn capture(server: &beichen_state::ServerState, eid: i32) -> Option<Self> {
        let e = server.entity_of(eid)?;
        let EntData::Mob(mob) = &e.data else { return None };
        Some(Self {
            meta: e.full_meta(),
            equipment: std::array::from_fn(|i| mob.living.equipment[PROTOCOL_EQUIPMENT_SLOTS[i].1].clone()),
        })
    }
}

/// Diff-before-send resync after a post-pairing mutation: every metadata slot
/// whose value differs from `before` is queued for the trackers (the same
/// `SynchedEntityData.set` change guard as `push_meta_if_changed`), and one
/// `SetEquipment` carrying only the changed slots goes out when any slot moved.
pub fn sync_mob_since(server: &mut beichen_state::ServerState, eid: i32, before: &MobSyncSnapshot) {
    let changed: Vec<(mc_protocol::item::EquipmentSlot, ItemStack)> = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        if !matches!(&e.data, EntData::Mob(_)) {
            return;
        }
        e.push_changed_meta_from(&before.meta);
        let EntData::Mob(mob) = &e.data else { return };
        PROTOCOL_EQUIPMENT_SLOTS
            .iter()
            .enumerate()
            .filter(|(i, (_, idx))| mob.living.equipment[*idx] != before.equipment[*i])
            .map(|(_, (slot, idx))| (*slot, mob.living.equipment[*idx].clone()))
            .collect()
    };
    if !changed.is_empty() {
        send_set_equipment(server, eid, changed);
    }
}

/// Unconditional full resync of a mob that was mutated after its pairing
/// bundle left: every non-default synched slot (baby flag, age, variants,
/// colours, sizes, …; shared flags excluded like a fresh entity's dirty set)
/// plus all 8 equipment slots when any is occupied. Use [`sync_mob_since`]
/// where a snapshot can be taken first; this is the fallback for paths that
/// cannot (the entity was created and mutated by code outside the caller).
pub fn broadcast_full_mob_sync(server: &mut beichen_state::ServerState, eid: i32) {
    let any_equipment = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let any = PROTOCOL_EQUIPMENT_SLOTS.iter().any(|(_, idx)| !mob.living.equipment[*idx].is_empty());
        for item in e.spawn_dirty_meta() {
            e.push_meta(item);
        }
        any
    };
    if any_equipment {
        broadcast_mob_equipment(server, eid);
    }
}

/// `LivingEntity.updatePlayersWithNewEquipment` (`LivingEntity`):
/// one `ClientboundSetEquipmentPacket` to the tracking players.
pub(crate) fn send_set_equipment(
    server: &mut beichen_state::ServerState,
    eid: i32,
    slots: Vec<(mc_protocol::item::EquipmentSlot, mc_protocol::item::ItemStack)>,
) {
    let mut body = Vec::with_capacity(64);
    mc_protocol::Encode::encode(
        &mc_protocol::packets::play_clientbound_world::SetEquipment {
            entity: eid,
            slots: slots
                .into_iter()
                .map(|(slot, stack)| mc_protocol::packets::play_clientbound_world::EquipmentEntry {
                    slot,
                    stack: if stack.is_empty() {
                        mc_protocol::item::Slot(None)
                    } else {
                        mc_protocol::item::Slot(Some(stack))
                    },
                })
                .collect(),
        },
        &mut body,
    );
    let threshold = server.play_threshold();
    let frame = beichen_net::frame_one(
        mc_protocol::packets::play_clientbound_world::SetEquipment::ID,
        &body,
        threshold,
    );
    let seen: Vec<i32> = server
        .players().tracker
        .tracked
        .get(&eid)
        .map(|t| t.seen_by.iter().copied().collect())
        .unwrap_or_default();
    for cid in seen {
        if let Some(p) = server.players().players.get(&cid) {
            p.conn.send_frame(&frame);
        }
    }
}

/// `LivingEntity.startUsingItem`'s `updatePlayersWithNewEquipment(level,
/// List.of(Pair.of(hand.asEquipmentSlot(), useItem)))` (`LivingEntity`):
/// only the use hand's slot goes out. The stack is read from the store, which
/// `SetMainHand` keeps in step with the goal's hand.
pub(crate) fn broadcast_mob_use_equipment(server: &mut beichen_state::ServerState, eid: i32, hand: mc_ai::Hand) {
    let (slot, idx) = match hand {
        mc_ai::Hand::MainHand => {
            (mc_protocol::item::EquipmentSlot::MainHand, beichen_player::entity::living::SLOT_MAINHAND)
        }
        mc_ai::Hand::OffHand => {
            (mc_protocol::item::EquipmentSlot::OffHand, beichen_player::entity::living::SLOT_OFFHAND)
        }
    };
    let stack = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        mob.living.equipment[idx].clone()
    };
    send_set_equipment(server, eid, vec![(slot, stack)]);
}

/// `EatBlockGoal.tick`'s success path (`EatBlockGoal`) plus
/// `Mob.ate()` — `Sheep.ate` (`Sheep`): the wool regrows and a
/// baby ages up by 60 seconds.
pub(crate) fn eat_block(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos, grass_to_dirt: bool) {
    let level = server.entity_level(eid);
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    if mob_griefing {
        if grass_to_dirt {
            // `level.levelEvent(2001, below, grass) + setBlock(DIRT, 2)`.
            if let Some(grass) = mc_data::block::Block::from_name("minecraft:grass_block") {
                let data = grass.default_state().0 as i32;
                server.broadcast_level_event_at(level, 2001, pos, data);
            }
            if let Some(dirt) = mc_data::block::Block::from_name("minecraft:dirt") {
                server.set_block(
                    level,
                    pos,
                    dirt.default_state(),
                    beichen_world::update::flags::UPDATE_ALL,
                );
            }
        } else {
            // `level.destroyBlock(pos, false)` (no drops).
            server.destroy_block(level, pos, false, None);
        }
    }
    // `Mob.ate()` — only `Sheep` overrides it.
    let sheep = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Sheep { .. })
    );
    if sheep {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let MobVariant::Sheep { sheared, .. } = &mut mob.variant {
                    *sheared = false;
                }
                let can_age_up = mob.can_age_up();
                if can_age_up {
                    crate::mobs::age_up(mob, 60, false);
                }
            }
        }
        interact::push_sheep_wool_meta(server, eid);
    }
}

/// `DoorBlock.setOpen(sourceEntity, level, state, pos, open)`
/// (`DoorBlock`): flip the door's `open` property with the
/// `setBlock(pos, state, 10)` write (`UPDATE_CLIENTS | UPDATE_NEIGHBORS`)
/// and fire `gameEvent(sourceEntity, open ? BLOCK_OPEN : BLOCK_CLOSE, pos)`
/// .
pub fn set_door_open(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, open: bool, source: Option<i32>) {
    let old = server.get_block(level, pos);
    if !old.is_in_tag("minecraft:wooden_doors") {
        return;
    }
    let Some(new) = old.with_property("open", if open { "true" } else { "false" }) else {
        return;
    };
    // `Block.UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE` is not what vanilla door
    // writes use: `setBlock(pos, state, 10)` = UPDATE_CLIENTS|UPDATE_NEIGHBORS.
    server.set_block(level, pos, new, 10);
    // `level.gameEvent(sourceEntity, shouldOpen ? BLOCK_OPEN : BLOCK_CLOSE,
    // pos)` (`DoorBlock`).
    use beichen_world::LevelAccess as _;
    let ev = if open {
        beichen_world::game_event::GameEvent::BLOCK_OPEN
    } else {
        beichen_world::game_event::GameEvent::BLOCK_CLOSE
    };
    server
        .level_ctx(level)
        .game_event_at(ev, pos, beichen_world::game_event::GameEventCtx::of_source(source));
}

/// `Mob.asValidTarget` (`Mob`) for one id: a live entity other than the mob itself (a player only while not
/// creative or spectator, `Mob`), that passes this mob's `canAttack`, class overrides included.
pub fn is_valid_mob_target(server: &beichen_state::ServerState, eid: i32, t: i32) -> bool {
    if t == eid {
        return false;
    }
    // `server.entity_of` only covers non-player entities, so the player case is checked first.
    let alive = match server.players().players.get(&t) {
        Some(p) => !p.dead && p.gamemode != beichen_player::GAMEMODE_CREATIVE && p.gamemode != beichen_player::GAMEMODE_SPECTATOR,
        None => server.entity_of(t).is_some_and(|e| !e.removed),
    };
    if !alive {
        return false;
    }
    let peaceful = server.core().config.difficulty == "peaceful";
    let Some(target) = resolve_entity_ref(server, t) else { return false };
    server.entity_of(eid).is_some_and(|e| match &e.data {
        EntData::Mob(m) => {
            let owner_eid = match &m.variant {
                MobVariant::Wolf { owner, .. } | MobVariant::Cat { owner, .. } | MobVariant::Parrot { owner, .. } => {
                    owner.and_then(|u| server.players().players.values().find(|p| p.identity.uuid == u).map(|p| p.eid))
                }
                _ => None,
            };
            let attacker = mc_ai::goals::AttackerFlags {
                type_id: m.type_id(),
                is_baby: mob_is_baby(m),
                player_created: golem::is_player_created(m),
                owner_eid,
            };
            mc_ai::goals::mob_can_attack(attacker, peaceful, &target)
        }
        _ => false,
    })
}

/// `Mob.getTarget()` = `asValidTarget(this.target)` (`Mob`): the stored target while it is still valid, so a
/// target that died or went creative reads as no target on the next read.
pub fn valid_target_id(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let t = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.target.as_ref().map(|t| t.id),
        _ => None,
    })?;
    is_valid_mob_target(server, eid, t).then_some(t)
}

/// `Mob.setTarget` (`Mob`) — the single write path for a mob's
/// target, used by the `AiAction::SetTarget` dispatch and by callers that need
/// to seed the target outside a goal tick.
///
/// Stores `asValidTarget(target)`: `null` for a creative/spectator player and
/// for anything `canAttack` refuses (`Mob`), which includes a dead
/// target. The goal already checked `canAttack` when it queued the action, but
/// the target can become invalid between the goal's check and this write, and
/// — more importantly — a goal that keeps re-asserting a stale target must not
/// resurrect it.
pub fn set_mob_target(server: &mut beichen_state::ServerState, eid: i32, id: Option<i32>) {
    // `Creeper.setTarget` (`Creeper`) returns before `super.setTarget`: a goat is
    // refused and the stored target stays as it was. `alert_others` reaches this write too.
    let refuses_goat = id.is_some_and(|t| {
        server
            .entity_of(t)
            .is_some_and(|g| matches!(&g.data, EntData::Mob(m) if m.type_name() == "minecraft:goat"))
    });
    if refuses_goat
        && server
            .entity_of(eid)
            .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:creeper"))
    {
        return;
    }
    let game_time = server.level(server.entity_level(eid)).world_ticks.game_time();
    let valid = id.filter(|t| is_valid_mob_target(server, eid, *t));
    // Resolve the snapshot before the mutable borrow below.
    let target_ref = valid.and_then(|t| resolve_entity_ref(server, t));
    let Some(e) = server.entity_of_mut(eid) else { return };
    // `Enderman.setTarget` stamps `targetChangeTime` from the mob's own `tickCount`.
    let now = e.tick_count();
    // `Mob.getRandom()` — the mob's own `Entity.random` stream.
    let mut rng = MobRng(&mut e.random);
    let EntData::Mob(mob) = &mut e.data else { return };
    // The target lives on the shared body (`ai.state.target`), the field every
    // reader uses (activation, anger, `store_mob_entity_ref`).
    // `Fox.setTarget` (`Fox`): a null target while defending ends the defence.
    if target_ref.is_none() && mob.type_name() == "minecraft:fox" {
        if let MobVariant::Fox { defending, .. } = &mut mob.variant {
            *defending = false;
        }
    }
    mob.ai.state.target = target_ref;
    let mut stared_cleared = false;
    let mut creepy_changed = false;
    if mob.type_name() == "minecraft:enderman" {
        // `Enderman.setTarget` (`Enderman`) reads its raw argument: `DATA_CREEPY` follows the call, even
        // when the target is refused above.
        creepy_changed = enderman::on_set_target(mob, id, now);
        // `Enderman.setTarget(null)` clears `DATA_STARED_AT` (`Enderman`).
        stared_cleared = id.is_none() && enderman::clear_stared_at(mob);
    }
    if mob.type_name() == "minecraft:zombified_piglin" {
        zombie::on_set_target(mob, valid, game_time, &mut rng);
    }
    if creepy_changed {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(17, mc_protocol::metadata::EntityDataValue::Boolean(id.is_some())));
    }
    if stared_cleared {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(18, mc_protocol::metadata::EntityDataValue::Boolean(false)));
    }
}

/// `MobWorld::entity_ref` equivalent for server-side callers (players live,
/// store mobs from the live store).
pub fn resolve_entity_ref(server: &beichen_state::ServerState, id: i32) -> Option<EntityRef> {
    if let Some(p) = server.players().players.get(&id) {
        return Some(player_entity_ref(p));
    }
    let level = server.entity_level(id);
    let e = server.level(level).entities.get(id)?;
    let EntData::Mob(mob) = &e.data else { return None };
    Some(store_mob_entity_ref(e, mob))
}

/// `LivingEntity.setLastHurtMob(target)` (`LivingEntity`) for a living `owner` (a player or a mob): a
/// living `target` is stored with the owner's own tick count (`lastHurtMobTimestamp = this.tickCount`), and
/// a non-living target clears it. Callers make it on the owner's landed hits: `Mob.doHurtTarget`
/// (`Mob`), `Player.attack` (`Player`), and the projectile owner (`AbstractArrow`,
/// `AbstractWindCharge`).
pub fn set_last_hurt_mob(server: &mut beichen_state::ServerState, owner: i32, target: i32) {
    let living = server.players().players.contains_key(&target)
        || server
            .entity_of(target)
            .is_some_and(|e| matches!(e.data, EntData::Mob(_) | EntData::ArmorStand { .. }));
    if let Some(p) = server.players_mut().players.get_mut(&owner) {
        let stamp = p.tick_count;
        p.last_hurt_mob = living.then_some((target, stamp));
        return;
    }
    let stamp = server.entity_of(owner).map_or(0, |e| e.tick_count);
    // The AI snapshot's mirror of the same field (`last_hurt_mob` + timestamp), read by goal code.
    let target_ref = if living { resolve_entity_ref(server, target) } else { None };
    if let Some(e) = server.entity_of_mut(owner) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.last_hurt_mob = living.then_some((target, stamp));
            m.ai.state.last_hurt_mob = target_ref;
            m.ai.state.last_hurt_mob_timestamp = stamp;
        }
    }
}

/// `Mob.doHurtTarget` (`Mob`): the attack-damage attribute
/// through the damage pipeline, the extra knockback (ATTACK_KNOCKBACK —
/// 0 for the ported mobs, so `causeExtraKnockback` is a no-op), fire aspect
/// (`EnchantmentHelper.doPostAttackEffects`), `setLastHurtMob` on a landed hit and the attack sound. The
/// weapon never wears: `ItemStack.hurtEnemy` is only the item hook (`Mob`).
///
/// `pub` for the testkit: the family tails (the bee's sting, the husk's, …) are only reachable through this
/// method, and a test that drives a mob's attack has no AI goal of its own to steer.
pub fn do_hurt_target(server: &mut beichen_state::ServerState, eid: i32, target: i32) -> bool {
    // A dying mob (`health <= 0` / death animation) must never land a melee hit.
    if server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.living.is_dead_or_dying()))
    {
        return false;
    }
    // (The record is made only when the hit lands; see below.)
    // `IronGolem.doHurtTarget` (`IronGolem`) rolls its own
    // damage (`attackDamage / 2 + random.nextInt(int(attackDamage))`) and
    // shoves the victim upward — a separate path from `Mob.doHurtTarget`.
    if server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::IronGolem { .. })))
        .unwrap_or(false)
    {
        return golem::iron_golem_attack(server, eid, target);
    }
    // `Warden.doHurtTarget` (`Warden`): its work before `super`.
    if warden::is_warden(server, eid) {
        warden::do_hurt_target_pre(server, eid);
    }
    let Some((damage, weapon, src_pos, attacker_level, attacker_type_name)) = ({
        let Some(e) = server.entity_of(eid) else {
            return false;
        };
        let EntData::Mob(mob) = &e.data else {
            return false;
        };
        Some((
            if mob.type_name() == "minecraft:hoglin" && mob_is_baby(mob) {
                0.5
            } else {
                mob.living.attributes.value_now("attack_damage") as f32
            },
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone(),
            // `DamageSources.mobAttack(this)`: the attacker is the direct entity, so its feet (`Entity.position()`).
            e.feet_pos(),
            e.level,
            mob.type_name(),
        ))
    }) else {
        return false;
    };
    if damage <= 0.0 {
        return false;
    }
    let _ = attacker_level;
    let weapon_components = health::stack_components(&server.core().enchantments, &weapon);
    let attacker_query = enchant::EntityQuery {
        entity_type_name: Some(attacker_type_name),
        ..Default::default()
    };
    let source = DamageSource {
        ty: damage::damage_type("minecraft:mob_attack")
            .or_else(|| damage::damage_type("minecraft:generic"))
            .unwrap(),
        causing: Some(attacker_query),
        direct: Some(attacker_query),
        source_position: None,
        direct_position: Some((src_pos.x, src_pos.y, src_pos.z)),
        is_direct: Some(true),
        weapon_components: Some(&weapon_components),
        direct_has_weapon: !weapon.is_empty(),
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: true,
        causing_is_player: false,
        direct_eid: Some(eid),
        direct_type_name: Some(attacker_type_name),
        location: None,
    };
    let damage = if !weapon_components.is_empty() {
        let reg = server.core().enchantments.clone();
        let victim_query = beichen_gameplay_world::entity_core::throwables::entity_query(server, target)
            .unwrap_or(enchant::EntityQuery {
                is_player: server.players().players.contains_key(&target),
                ..Default::default()
            });
        enchant::modify_damage(
            &reg,
            &weapon_components,
            victim_query,
            source.query(),
            damage,
            &mut health::McRand(server.game_rng()),
        )
    } else {
        damage
    };
    let hurt = hurt_target_with(server, eid, target, source, damage);
    if !hurt {
        return false;
    }
    // `Mob.doHurtTarget` (`Mob`): `setLastHurtMob(target)` once the hit has landed.
    set_last_hurt_mob(server, eid, target);
    // `EnchantmentHelper.doPostAttackEffects` → fire aspect
    // (`EnchantmentHelper` `fire_aspect` post-attack: 4 * level seconds).
    let fire_aspect = mc_loot::enchantment_level(&weapon, "minecraft:fire_aspect");
    if fire_aspect > 0 {
        ignite_entity_seconds(server, target, 4.0 * fire_aspect as f32);
    }
    // `Mob.doHurtTarget` (`Mob`) only calls `ItemStack.hurtEnemy`, which runs the item hook and never
    // damages the stack; `postHurtEnemy`'s `hurtAndBreak` is the player attack path (`Player`). A mob's
    // weapon does not wear on melee.
    // Family `doHurtTarget` overrides.
    let attacker_type = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => m.type_name(),
            _ => "",
        })
        .unwrap_or("");
    // `Mob.doHurtTarget` → `setLastHurtMob(target)` (`Mob`), after `wasHurt`. The creeper's override
    // (`Creeper`) never reaches it.
    if attacker_type != "minecraft:creeper" {
        set_last_hurt_mob(server, eid, target);
    }
    match attacker_type {
        // `Creeper.doHurtTarget` (`Creeper`): the attack always
        // reports success but deals no damage — the creeper kills with its
        // explosion. The vanilla `Mob.doHurtTarget` body is skipped entirely,
        // so the sound/swing side effects do not run either.
        "minecraft:creeper" => return creeper::do_hurt_target(),
        // `Bee.doHurtTarget` (`Bee`): the sting on a landed hit (stinger, poison, `setHasStung`).
        "minecraft:bee" => bee::on_melee_hit_sting(server, eid, target),
        // `Husk.doHurtTarget` (`Husk`).
        "minecraft:husk" => zombie::on_melee_hit_husk(server, eid, target),
        // `WitherSkeleton.doHurtTarget` (`WitherSkeleton`).
        "minecraft:wither_skeleton" => skeleton::on_melee_hit_wither(server, target),
        // `Frostbite.doHurtTarget` (26.4): Freezing on a landed hit.
        "minecraft:frostbite" => frostbite::on_melee_hit_freezing(server, target),
        // `CaveSpider.doHurtTarget` (`CaveSpider`) — the poison.
        "minecraft:cave_spider" => spider::on_melee_hit_cave_spider(server, eid, target),
        // `Hoglin.doHurtTarget` / `Zoglin.doHurtTarget` (`Hoglin`,
        // `Zoglin`): attack animation + sound + `onHitTarget` +
        // `HoglinBase.throwTarget`'s knockback (only when the hit landed).
        "minecraft:hoglin" | "minecraft:zoglin" => {
            if hurt {
                hoglin::on_melee_hit(server, eid, target);
            }
        }
        // `Ravager.doHurtTarget` (`Ravager`) — the attack
        // animation tick + sound (the shared path already applied damage).
        "minecraft:ravager" => ravager::do_hurt_target(server, eid, target),
        _ => {}
    }
    true
}

/// The victim half of `Mob.doHurtTarget` / `RamTarget.tick`: a
/// player takes the hit through `hurtServer` with the attacker recorded, a mob
/// through [`hurt_mob`]. Returns whether the hit landed (a health drop for a
/// player, the `hurtServer` boolean for a mob).
pub fn hurt_target_with(
    server: &mut beichen_state::ServerState,
    attacker: i32,
    target: i32,
    source: DamageSource<'_>,
    damage: f32,
) -> bool {
    if server.players().players.contains_key(&target) {
        let before = server.players().players.get(&target).map(|p| p.health).unwrap_or(0.0);
        health::hurt_player_with_attacker(server, target, source, damage, None, Some(attacker));
        server.players().players.get(&target).map(|p| p.health < before).unwrap_or(false)
    } else {
        hurt_mob(server, target, &source, damage, Some(attacker))
    }
}

/// `Enderman.teleport()` (`Enderman`,
/// 26.3): `getX/Y/Z` plus the `±32 × 64 × ±32` offset — drawn from
/// `this.random`, the enderman's own `Entity.random` stream (`Entity`)
/// — then `teleport(x, y, z)`, which refuses while the enderman
/// is a passenger and passes `#enderman_does_not_teleport_to` as the
/// `randomTeleport` avoidance tag.
pub fn teleport_entity(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) else { return false };
    let Some(dest) = server.entity_random(eid).map(|rng| enderman::random_teleport_destination(feet, rng)) else {
        return false;
    };
    teleport_entity_to(server, eid, dest.x, dest.y, dest.z)
}

/// `Enderman.teleport(double, double, double)` (`Enderman`, 26.3).
/// A passenger never teleports; a successful move fires the
/// `GameEvent.TELEPORT`, `levelEvent(2018)` (the directional portal particle,
/// the packed position delta in its data) and the two teleport sounds, all
/// only when the enderman is not silent.
pub fn teleport_entity_to(server: &mut beichen_state::ServerState, eid: i32, xx: f64, yy: f64, zz: f64) -> bool {
    if server.entity_of(eid).and_then(|e| e.vehicle).is_some() {
        return false;
    }
    let Some(old) = server.entity_of(eid).map(|e| e.feet_pos()) else { return false };
    if !random_teleport(
        server,
        eid,
        xx,
        yy,
        zz,
        true,
        Some("minecraft:enderman_does_not_teleport_to"),
    ) {
        return false;
    }
    let level = server.entity_level(eid);
    let new_pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or(old);
    let old_block = BlockPos::new(old.x.floor() as i32, old.y.floor() as i32, old.z.floor() as i32);
    let new_block = BlockPos::new(
        new_pos.x.floor() as i32,
        new_pos.y.floor() as i32,
        new_pos.z.floor() as i32,
    );
    if !mob_is_silent(server, eid) {
        // `BlockUtil.clampedPackDifferenceInPosition(oldBlockPos,
        // blockPosition(), 127, 127, 127)` (`Enderman`).
        let packed = clamped_pack_difference_in_position(old_block, new_block, 127);
        entities::broadcast_level_event(server, level, 2018, old_block, packed);
        let from = Vec3::new(old.x, old.y, old.z);
        broadcast_sound(
            server,
            level,
            "minecraft:entity.enderman.teleport",
            from,
            SoundSource::Hostile,
            1.0,
            1.0,
        );
        broadcast_sound(
            server,
            level,
            "minecraft:entity.enderman.teleport",
            new_pos,
            SoundSource::Hostile,
            1.0,
            1.0,
        );
    }
    true
}

/// `Enderman.repeatedlyTryToTeleport` (`Enderman`, 26.3): up to 64
/// `teleport()` attempts, none while the enderman is a passenger.
pub fn repeatedly_try_to_teleport(server: &mut beichen_state::ServerState, eid: i32) {
    if server.entity_of(eid).and_then(|e| e.vehicle).is_some() {
        return;
    }
    for _ in 0..64 {
        if teleport_entity(server, eid) {
            return;
        }
    }
}

/// `BlockUtil.clampedPackDifferenceInPosition` (`util/BlockUtil`):
/// the X/Z/Y packed delta the `levelEvent` 2017/2018/2016 particles decode.
pub fn clamped_pack_difference_in_position(from: BlockPos, to: BlockPos, radius: i32) -> i32 {
    let r = radius.clamp(0, 127);
    let dx = (to.x - from.x).clamp(-127, 127);
    let dy = (to.y - from.y).clamp(-127, 127);
    let dz = (to.z - from.z).clamp(-127, 127);
    ((dx + r) & 0xFF) << 16 | ((dy + r) & 0xFF) << 8 | ((dz + r) & 0xFF)
}

/// The landing search of `LivingEntity.randomTeleport(xx, yy, zz, showParticles, avoidanceTag)`
/// (`LivingEntity`, 26.3), shared by mobs and players.
/// It clamps X/Z into the world border (`clampVec3ToBound`), walks down from the clamped
/// target to the first `#entities_can_teleport_to` block and keeps the landing
/// only when that block is not in the avoidance tag (`checkPositionAndTeleport`),
/// the `width` x `height` box at the landing is collision- and liquid-free, and no
/// block of the box is in the avoidance tag. Returns the landing feet position.
/// The type's `canRandomlyTeleportTo` is the caller's check. A target outside a
/// loaded chunk refuses (`hasChunkAt`).
pub fn random_teleport_landing(
    server: &beichen_state::ServerState,
    level: LevelId,
    xx: f64,
    yy: f64,
    zz: f64,
    width: f64,
    height: f64,
    avoidance_tag: Option<&str>,
) -> Option<Vec3> {
    // `worldBorder.clampVec3ToBound(xx, y, zz)` — X/Z into the border with the vanilla
    // `9.999999747378752E-6` edge epsilon; Y passes through.
    let (cx, cz) = server.level(level).border.clamp_xz_to_bounds(xx, zz);
    let clamped = Vec3::new(cx, yy, cz);
    let world = &server.level(level).world;
    let mut y = clamped.y;
    let mut pos = BlockPos::new(clamped.x.floor() as i32, y.floor() as i32, clamped.z.floor() as i32);
    // `level.hasChunkAt(pos)` (`Level`): the port keeps only generated chunks.
    if world.chunk(mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4)).is_none() {
        return None;
    }
    let mut landed: Option<BlockPos> = None;
    while pos.y > world.range.min_y {
        pos = BlockPos::new(pos.x, pos.y - 1, pos.z);
        if world.block_state(pos).is_in_tag("minecraft:entities_can_teleport_to") {
            landed = Some(pos);
            break;
        }
        y -= 1.0;
    }
    let landing = landed?;
    if avoidance_tag.is_some_and(|tag| world.block_state(landing).is_in_tag(tag)) {
        return None;
    }
    let half = Vec3::new(width / 2.0, 0.0, width / 2.0);
    let aabb = mc_data::math::Aabb::new(
        clamped.x - half.x,
        y,
        clamped.z - half.z,
        clamped.x + half.x,
        y + height,
        clamped.z + half.z,
    );
    let getter = PhysicsWorld { world };
    let blocked = mc_physics::collides_with_anything_new(aabb, aabb, &getter, &[], None);
    let liquid = mc_physics::is_in_water(aabb, &getter) || mc_physics::is_in_lava(aabb, &getter);
    if blocked || liquid {
        return None;
    }
    // `level.findBlocksIn(aabb).filterState(isInvalidPosition).anyMatched()`.
    if let Some(tag) = avoidance_tag {
        for bx in (aabb.min_x.floor() as i32)..=(aabb.max_x.floor() as i32) {
            for by in (aabb.min_y.floor() as i32)..=(aabb.max_y.floor() as i32) {
                for bz in (aabb.min_z.floor() as i32)..=(aabb.max_z.floor() as i32) {
                    if world.block_state(BlockPos::new(bx, by, bz)).is_in_tag(tag) {
                        return None;
                    }
                }
            }
        }
    }
    Some(Vec3::new(clamped.x, y, clamped.z))
}

/// `LivingEntity.randomTeleport(xx, yy, zz, showParticles, avoidanceTag)` for a mob
/// (`LivingEntity`, 26.3): the [`random_teleport_landing`] search, then the
/// type's `canRandomlyTeleportTo` (`Enderman`: the block below the landing must
/// not be water), then the move, the particles and the navigation stop.
pub fn random_teleport(
    server: &mut beichen_state::ServerState,
    eid: i32,
    xx: f64,
    yy: f64,
    zz: f64,
    show_particles: bool,
    avoidance_tag: Option<&str>,
) -> bool {
    let (width, height) = {
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        let (w, h) = mob.dims();
        (w as f64, h as f64)
    };
    let level = server.entity_level(eid);
    let Some(feet) = random_teleport_landing(server, level, xx, yy, zz, width, height, avoidance_tag)
    else {
        return false;
    };
    // `canRandomlyTeleportTo(xx, y, zz)` (`Enderman`).
    if is_enderman(server, eid) {
        let below = BlockPos::new(
            feet.x.floor() as i32,
            (feet.y.floor() as i32).saturating_sub(1),
            feet.z.floor() as i32,
        );
        if mc_ai::world::is_water_state(server.level(level).world.block_state(below)) {
            return false;
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = Vec3::new(feet.x, feet.y + height / 2.0, feet.z);
        e.vel = Vec3::ZERO;
    }
    // `if (showParticles) level.broadcastEntityEvent(this, (byte)46)`.
    if show_particles {
        broadcast_entity_event(server, eid, 46);
    }
    // `if (this instanceof PathfinderMob) getNavigation().stop()`.
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.ai.navigation.stop();
    }
    true
}

pub(crate) fn is_enderman(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Enderman { .. })
    )
}

/// `source.getDirectEntity() instanceof AbstractThrownPotion`
/// (`Enderman`): the port's thrown potions are `EntData::Throwable`
/// with `ThrowableKind::ThrownPotion`.
pub(crate) fn is_thrown_potion_source(source: &DamageSource<'_>) -> bool {
    source
        .direct
        .as_ref()
        .and_then(|q| q.entity_type_name)
        .is_some_and(|name| {
            matches!(
                name,
                "minecraft:splash_potion" | "minecraft:lingering_potion"
            )
        })
}

/// `PotionContents.is(TagKey<Potion>)` (`PotionContents`): no custom
/// effects, a present `potion`, and that `minecraft:potion` entry in the named
/// tag. The four water tags (`douses_fire`, `extinguishes_entities`,
/// `hurts_water_sensitive_entities`, `rehydrates_axolotls`) each hold
/// `minecraft:water` alone (`PotionTagsProvider`, 26.3).
pub fn potion_in_tag(
    contents: &mc_rules::consumables::PotionContents,
    tag: &str,
) -> bool {
    if !contents.custom_effects.is_empty() {
        return false;
    }
    match contents
        .potion
        .as_deref()
        .and_then(|p| mc_data::registry::protocol_id("minecraft:potion", p))
    {
        Some(id) => mc_data::tags::contains(
            "minecraft:potion",
            tag,
            id.clamp(0, u16::MAX as i32) as u16,
        ),
        None => false,
    }
}

/// `LivingEntity.isSensitiveToWater()` (`LivingEntity`) — true for
/// exactly the four 26.3 overrides: `Enderman`, `Blaze`,
/// `Strider` and `SnowGolem`.
pub fn is_sensitive_to_water(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(mob))
            if matches!(
                mob.variant,
                MobVariant::Enderman { .. }
                    | MobVariant::Blaze { .. }
                    | MobVariant::Strider { .. }
                    | MobVariant::SnowGolem { .. }
            )
    )
}

/// `PotionContents.is(PotionTags.HURTS_WATER_SENSITIVE_ENTITIES)`
/// (`Enderman`): the thrown stack's `potion` is in the tag. The tag
/// holds only `minecraft:water` (`PotionTagsProvider`, 26.3).
pub(crate) fn potion_hurts_water_sensitive_entities(server: &beichen_state::ServerState, source: &DamageSource<'_>) -> bool {
    let Some(direct_eid) = source.direct_eid else {
        // Only a thrown potion reaches here with a direct eid. A lingering cloud's instant damage is
        // `indirectMagic(cloud, owner)` (`AreaEffectCloud`), so `Enderman.hurtServer` never takes its
        // `hurtWithCleanWater` arm for it (`Enderman`), and its contents never carry the water tag
        // (`PotionContents.is` needs no custom effects, `PotionContents`). Nothing to read here.
        return false;
    };
    let stack = server.entity_of(direct_eid).and_then(|e| match &e.data {
        EntData::Throwable { stack, .. } => Some(stack.clone()),
        _ => None,
    });
    let Some(stack) = stack else { return false };
    let ci = beichen_gameplay_world::items::consumables_parse(&stack);
    let Some(contents) = &ci.potion_contents else { return false };
    potion_in_tag(contents, "hurts_water_sensitive_entities")
}

/// `Entity.isSilent()`.
pub(crate) fn mob_is_silent(server: &beichen_state::ServerState, eid: i32) -> bool {
    server.entity_of(eid).map(|e| e.silent).unwrap_or(false)
}

/// `RangedAttackMob.rangedAttackUncertainty(level)`
/// (`RangedAttackMob`, 26.3):
/// `14 - level.getDifficulty().getId() * 4` by default, overridden per type.
/// The four 26.3 overrides the port carries: `SnowGolem` 12.0
/// (`SnowGolem`), `Llama` 10.0 (`Llama`), `Witch`
/// 8.0 (`Witch`) and `Drowned`, whose field defaults to `-1`
/// so it falls back to the interface's difficulty formula
/// (`Drowned`).
pub fn ranged_attack_uncertainty(server: &beichen_state::ServerState, name: &str) -> f32 {
    match name {
        // `SnowGolem.rangedAttackUncertainty` (`SnowGolem`).
        "minecraft:snow_golem" => 12.0,
        // `Llama.rangedAttackUncertainty` (`Llama`).
        "minecraft:llama" | "minecraft:trader_llama" => 10.0,
        // `Drowned.rangedAttackUncertainty` (`Drowned`) returns
        // its `rangedAttackUncertainty` field when it is `>= 0` and the
        // interface default otherwise. The field defaults to `-1.0F` and only
        // `setRangedAttackUncertainty` (a `@VisibleForTesting` seam with no
        // gameplay caller in 26.3) writes it, so the default is the real
        // answer here.
        "minecraft:drowned" => (14 - difficulty_id(beichen_combat::health::difficulty_damage(server)) * 4) as f32,
        "minecraft:witch" => 8.0,
        _ => (14 - difficulty_id(beichen_combat::health::difficulty_damage(server)) * 4) as f32,
    }
}

/// `Entity.igniteForSeconds(float)` for a player or a store mob.
pub fn ignite_entity_seconds(server: &mut beichen_state::ServerState, eid: i32, seconds: f32) {
    let ticks = (seconds * 20.0) as i32;
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.fire_ticks = p.fire_ticks.max(ticks);
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.remaining_fire_ticks = e.remaining_fire_ticks.max(ticks);
    }
}

/// `Difficulty.getId` (`Difficulty`) — PEACEFUL..HARD = 0..3; drives the
/// `14 - id * 4` projectile uncertainty and `setBaseDamageFromMob`.
pub fn difficulty_id(d: damage::Difficulty) -> i32 {
    match d {
        damage::Difficulty::Peaceful => 0,
        damage::Difficulty::Easy => 1,
        damage::Difficulty::Normal => 2,
        damage::Difficulty::Hard => 3,
    }
}

/// `RangedAttackMob.performRangedAttack` for the bow-armed skeleton family
/// (`AbstractSkeleton`):
/// `Projectile.spawnProjectileUsingShoot(arrow, level, stack, xd,
/// yd + dist * 0.2, zd, 1.6F, this.rangedAttackUncertainty(level))` from the shooter's eye
/// minus 0.1, with `AbstractArrow.setBaseDamageFromMob(power)`
/// (`AbstractArrow`).
/// The uncertainty is `RangedAttackMob`'s default `14 - difficulty * 4`.
/// Public so the ranged-target tests can drive the family directly; the target
/// resolves through [`resolve_entity_ref`], so a player works.
pub fn shoot_arrow(server: &mut beichen_state::ServerState, eid: i32, target: i32, power: f32) {
    let Some((feet, eye_y, (difficulty_id, uncertainty), level, y_rot, x_rot, shooter_type)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let h = mob.dims().1 as f64;
        // The store keeps the physics centre, so the feet are `pos.y - h / 2`.
        let feet = Vec3::new(e.pos.x, e.pos.y - h / 2.0, e.pos.z);
        // `getEyeY()` = feet + `getEyeHeight()`, the type's `eyeHeight(...)` (skeleton 1.74).
        let eye_y = feet.y + mob.eye_height() as f64;
        let difficulty_id = difficulty_id(beichen_combat::health::difficulty_damage(server));
        // `this.rangedAttackUncertainty(serverLevel)`
        // (`AbstractSkeleton`, 26.3 replaces the inlined
        // `14 - difficulty * 4`).
        let uncertainty = ranged_attack_uncertainty(server, mob.type_name());
        Some((feet, eye_y, (difficulty_id, uncertainty), e.level, e.y_rot, e.x_rot, mob.type_name()))
    }) else {
        return;
    };
    let Some(t) = resolve_entity_ref(server, target) else { return };
    let aim = skeleton_arrow_aim(feet, eye_y, t.pos, t.bb_height);
    // Vanilla `position` = `getEyeY() - 0.10000000149011612` (`AbstractArrow`); the store keeps the physics
    // CENTER, so add the arrow's half-height (0.25).
    let spawn = Vec3::new(feet.x, eye_y - MOB_ARROW_SPAWN_EYE_OFFSET + 0.25, feet.z);
    // `getArrow` type extras (`AbstractSkeleton`):
    // `Stray.getArrow` adds Slowness 600 ticks (`Stray`),
    // `Bogged.getArrow` adds Poison 100 ticks (`Bogged`), and
    // `WitherSkeleton.getArrow` ignites the arrow for 100 s
    // (`WitherSkeleton` — the hit then ignites the victim for
    // 5 s, `AbstractArrow`).
    let potion = match shooter_type {
        "minecraft:stray" => mc_rules::effects::MobEffect::from_name("minecraft:slowness")
            .map(|e| (e, 600)),
        "minecraft:bogged" => mc_rules::effects::MobEffect::from_name("minecraft:poison")
            .map(|e| (e, 100)),
        // `Parched.getArrow` (`Parched`): Weakness 600.
        "minecraft:parched" => mc_rules::effects::MobEffect::from_name("minecraft:weakness")
            .map(|e| (e, 600)),
        _ => None,
    }
    .map(|(eff, duration)| mc_protocol::item::PotionContents {
        potion: None,
        custom_color: None,
        custom_effects: vec![mc_protocol::item::MobEffectInstance {
            effect: eff.id as i32,
            amplifier: 0,
            duration,
            ambient: false,
            show_particles: true,
            show_icon: true,
            hidden_effect: None,
        }],
        custom_name: None,
    });
    // The arrow's own `Entity.random` stream carries the constructor rolls:
    // `AbstractArrow.setBaseDamageFromMob` (`AbstractArrow`,
    // `power * 2 + this.random.triangle(d * 0.11, 0.57425)`) and
    // `Projectile.getMovementToShoot` (`Projectile`, one
    // `this.random.triangle(0, 0.0172275 * uncertainty)` per axis). The
    // spawned arrow continues the stream (`spawn_entity_built`).
    let arrow_eid = entities::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let base_damage = mob_arrow_base_damage(power, difficulty_id as i32, || rng.next_f64());
        let vel = shoot_direction(
            aim.xd,
            aim.vertical_offset(),
            aim.zd,
            1.6,
            uncertainty,
            rng,
        );
        let (yaw, pitch) = velocity_rotations(vel);
        (
            EntData::Arrow {
                base_damage,
                crit: false,
                pickup: 0,
                life: 0,
                in_ground: false,
                in_ground_time: 0,
                in_block_state: None,
                pierce: 0,
                owner: Some(eid),
                spectral: false,
                potion: potion.map(Box::new),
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
    if shooter_type == "minecraft:wither_skeleton" {
        ignite_entity_seconds(server, arrow_eid, 100.0);
    }
    // `AbstractSkeleton.performRangedAttack`'s shoot sound
    // (`SoundEvents.SKELETON_SHOOT`, pitch `1 / (rand * 0.4 + 0.8)`) — the
    // shooter's own `getRandom()` (`AbstractSkeleton`).
    let pitch = server
        .entity_random(eid)
        .map(|rng| 1.0 / (rng.next_f32() * 0.4 + 0.8))
        .unwrap_or(1.0);
    broadcast_sound(server, level, "minecraft:entity.skeleton.shoot", feet, SoundSource::Hostile, 1.0, pitch);
    let _ = (y_rot, x_rot);
}

/// `Drowned.performRangedAttack` (`Drowned`, 26.3) — the trident
/// throw: the same launch math as the skeleton arrow (speed 1.6) but with
/// `this.rangedAttackUncertainty(serverLevel)`, which for a drowned is the
/// interface default (`14 - difficulty * 4`) unless
/// `setRangedAttackUncertainty` overrode the field (`Drowned`);
/// the trident is not consumed. Public for the ranged-target tests; the target
/// resolves through [`resolve_entity_ref`].
pub fn throw_trident(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some((eye, uncertainty, level, held)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let h = mob.dims().1 as f64;
        let eye = Vec3::new(e.pos.x, e.pos.y - h / 2.0 + h * 0.85, e.pos.z);
        // `mainHandItem.is(Items.TRIDENT) ? mainHandItem : new ItemStack(Items.TRIDENT)`
        // (`Drowned`): the held stack keeps its enchantments.
        let main = &mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
        let held = if main.item.name() == "minecraft:trident" {
            main.clone()
        } else {
            beichen_player::entity::nbt::default_trident_stack()
        };
        Some((
            eye,
            ranged_attack_uncertainty(server, "minecraft:drowned"),
            e.level,
            held,
        ))
    }) else {
        return;
    };
    let Some(t) = resolve_entity_ref(server, target) else { return };
    let xd = t.pos.x - eye.x;
    let yd = (t.pos.y + t.bb_height as f64 / 3.0) - (eye.y - 0.1);
    let zd = t.pos.z - eye.z;
    let dist = (xd * xd + zd * zd).sqrt();
    let spawn = Vec3::new(eye.x, eye.y - 0.1 + 0.25, eye.z);
    // The trident's own `Entity.random` stream carries the launch spread
    // (`Projectile.getMovementToShoot`, `Projectile`); the
    // spawned trident continues the stream (`spawn_entity_built`).
    entities::spawn_entity_built(server, level, Some(eid), spawn, |rng| {
        let vel = shoot_direction(
            xd,
            yd + dist * 0.20000000298023224,
            zd,
            1.6,
            uncertainty,
            rng,
        );
        let (yaw, pitch) = velocity_rotations(vel);
        (
            EntData::new_trident(held, Some(eid), 0),
            vel,
            yaw,
            pitch,
        )
    });
    // `Drowned.performRangedAttack`'s shoot sound (`Drowned`) —
    // the drowned's own `getRandom()`.
    let p = server
        .entity_random(eid)
        .map(|rng| 1.0 / (rng.next_f32() * 0.4 + 0.8))
        .unwrap_or(1.0);
    broadcast_sound(server, level, "minecraft:entity.drowned.shoot", eye, SoundSource::Hostile, 1.0, p);
}

/// `Projectile.getMovementToShoot` (`Projectile`): normalize the
/// direction, add the `triangle(0, 0.0172275 * uncertainty)` spread per axis,
/// scale by `pow`.
pub fn shoot_direction(
    xd: f64,
    yd: f64,
    zd: f64,
    pow: f32,
    uncertainty: f32,
    rng: &mut impl Rng,
) -> Vec3 {
    let len = (xd * xd + yd * yd + zd * zd).sqrt();
    // `Vec3.normalize` (Vec3) is ZERO below 9.999999747378752E-6, not 1e-7; the three spread draws
    // still happen on a zero direction (`getMovementToShoot` always adds them, Projectile).
    let (nx, ny, nz) = if len < 9.999999747378752E-6 {
        (0.0, 0.0, 0.0)
    } else {
        (xd / len, yd / len, zd / len)
    };
    let dev = 0.0172275 * uncertainty as f64;
    let mut spread = || dev * (rng.random::<f64>() - rng.random::<f64>());
    Vec3::new(
        (nx + spread()) * pow as f64,
        (ny + spread()) * pow as f64,
        (nz + spread()) * pow as f64,
    )
}

/// `AbstractArrow(type, mob, ...)`'s spawn point is `mob.getEyeY() - 0.10000000149011612` (`AbstractArrow`);
/// the literal is the float `0.1F` widened to double.
pub const MOB_ARROW_SPAWN_EYE_OFFSET: f64 = 0.10000000149011612;

/// The offsets `AbstractSkeleton.performRangedAttack` aims with (`AbstractSkeleton`): `xd`, `yd` before the
/// `dist * 0.2` lift, `zd`, and the horizontal `dist`.
#[derive(Clone, Copy, Debug)]
pub struct ArrowAim {
    pub xd: f64,
    pub yd: f64,
    pub zd: f64,
    pub dist: f64,
}

impl ArrowAim {
    /// The 26.4 skeleton calculation uses a double, not a widened float.
    pub fn vertical_offset(&self) -> f64 {
        self.yd + self.dist * 0.2
    }
}

/// `AbstractSkeleton.performRangedAttack`'s aim. `shooter_feet` is `this.getX()/getY()/getZ()`, `shooter_eye_y` its
/// `getEyeY()`, and `target_feet` / `target_height` the target's `getX()/getY()/getZ()` and `getBbHeight()`.
pub fn skeleton_arrow_aim(
    shooter_feet: Vec3,
    shooter_eye_y: f64,
    target_feet: Vec3,
    target_height: f32,
) -> ArrowAim {
    let xd = target_feet.x - shooter_feet.x;
    // `target.getY(0.3333333333333333) - arrow.getY()` (`AbstractSkeleton`): `Entity.getY(double)` is
    // `position.y + getBbHeight() * progress` (`Entity`); `arrow.getY()` is the eye minus 0.1.
    let yd = (target_feet.y + target_height as f64 * 0.3333333333333333)
        - (shooter_eye_y - MOB_ARROW_SPAWN_EYE_OFFSET);
    let zd = target_feet.z - shooter_feet.z;
    let dist = (xd * xd + zd * zd).sqrt();
    ArrowAim { xd, yd, zd, dist }
}

/// `AbstractArrow.setBaseDamageFromMob` (`AbstractArrow`): `setBaseDamage(power * 2.0F +
/// this.random.triangle(difficulty * 0.11, 0.57425))`. `triangle(mode, dev)` is `mode + dev * (nextDouble() -
/// nextDouble())` (`RandomSource`), summed first; the `power * 2.0F` float joins that sum in double.
pub fn mob_arrow_base_damage(power: f32, difficulty_id: i32, mut next_f64: impl FnMut() -> f64) -> f64 {
    // `triangle(mode, dev)` draws `nextDouble()` twice, left to right (`RandomSource.triangle`).
    let first = next_f64();
    let second = next_f64();
    let triangle = difficulty_id as f64 * 0.11 + 0.57425 * (first - second);
    (power * 2.0) as f64 + triangle
}

/// `Projectile.shoot`'s rotation writes: `atan2(x, z)` / `atan2(y, |xz|)`.
pub fn velocity_rotations(vel: Vec3) -> (f32, f32) {
    let sd = (vel.x * vel.x + vel.z * vel.z).sqrt();
    (
        (mc_ai::mth::atan2(vel.x, vel.z) * 57.2957763671875) as f32,
        (mc_ai::mth::atan2(vel.y, sd) * 57.2957763671875) as f32,
    )
}


#[cfg(test)]
mod sync_and_conversion_tests {
    use super::*;
    use mc_ai::brain::{Brain, LookTarget, NearestVisibleLivingEntities, WalkTarget};

    #[test]
    fn protocol_equipment_slots_cover_all_eight_including_saddle() {
        assert_eq!(PROTOCOL_EQUIPMENT_SLOTS.len(), 8);
        assert_eq!(
            PROTOCOL_EQUIPMENT_SLOTS[7],
            (
                mc_protocol::item::EquipmentSlot::Saddle,
                beichen_player::entity::living::SLOT_SADDLE,
            )
        );
    }

    #[test]
    fn brain_forget_entity_clears_single_targets_and_retains_others() {
        let mut brain = Brain::new();
        brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(42));
        brain.set(MemoryModuleType::HurtByEntity, MemoryValue::Entity(42));
        brain.set(MemoryModuleType::AvoidTarget, MemoryValue::Entity(99));
        brain.set(
            MemoryModuleType::LookTarget,
            MemoryValue::LookTarget(LookTarget {
                pos: Vec3::ZERO,
                block_pos: BlockPos::new(0, 0, 0),
                entity_id: Some(42),
            }),
        );
        brain.set(
            MemoryModuleType::WalkTarget,
            MemoryValue::WalkTarget(WalkTarget {
                target: LookTarget {
                    pos: Vec3::ZERO,
                    block_pos: BlockPos::new(0, 0, 0),
                    entity_id: Some(42),
                },
                speed_modifier: 1.0,
                close_enough_dist: 1,
            }),
        );
        brain.set(
            MemoryModuleType::NearestLivingEntities,
            MemoryValue::EntityList(vec![10, 42, 99]),
        );
        brain.set(
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryValue::NearestVisible(NearestVisibleLivingEntities { ids: vec![42, 99] }),
        );

        brain_forget_entity(&mut brain, 42);

        assert!(!brain.has_memory(MemoryModuleType::AttackTarget));
        assert!(!brain.has_memory(MemoryModuleType::HurtByEntity));
        assert!(!brain.has_memory(MemoryModuleType::LookTarget));
        assert!(!brain.has_memory(MemoryModuleType::WalkTarget));
        assert_eq!(brain.get_entity(MemoryModuleType::AvoidTarget), Some(99));
        match brain.get(MemoryModuleType::NearestLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => assert_eq!(ids, &[10, 99]),
            other => panic!("unexpected NearestLivingEntities: {other:?}"),
        }
        match brain.get(MemoryModuleType::NearestVisibleLivingEntities) {
            Some(MemoryValue::NearestVisible(v)) => assert_eq!(v.ids, vec![99]),
            other => panic!("unexpected NearestVisibleLivingEntities: {other:?}"),
        }
    }
}
