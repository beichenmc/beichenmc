//! Tamable-pet family — `wolf`, `cat`, `ocelot`, `fox`, `parrot`
//! (`{wolf,feline,fox,parrot}`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. Holds
//! `register_goals`, `mob_interact` (taming/feeding/sit/collar) and the
//! collar-dye helper `ItemStack.interactLivingEntity` calls.
//!
//! `SitWhenOrderedToGoal`, `FollowOwnerGoal` and `BegGoal` live at the bottom of
//! this file and read the generic `TamableView` that `fill_tamable` fills, so one
//! implementation serves wolf, cat and parrot.
//!
//! `WolfAvoidLlamaGoal` (wolf priority 3) is here too: a strength-weighted flee from llamas
//! (`Wolf`). Parrot's poison cookie and `imitateNearbyMobs` are also in this file.
//!
//! Owner defence (`OwnerHurtByTargetGoal` priority 1, `OwnerHurtTargetGoal` priority 2, wolves
//! only: `Wolf`; cats and parrots register no owner-hurt target goal in 26.3).
//!
//! Documented omissions: `NonTameRandomTargetGoal`,
//! `ResetUniversalAngerTargetGoal`, `OcelotAttackGoal`, Fox's faceplant/stalk/pounce/sleep/shelter/eat-berries
//! goals and Parrot's wander/`LandOnOwnersShoulderGoal`. The port keeps the shared
//! Float/Panic/LeapAttack/MeleeAttack/Breed/Tempt/Avoid/Stroll/Look goals and
//! the closest available target goals.
//!
//! Shoulder riding (`ShoulderRidingEntity`, `LandOnOwnersShoulderGoal`) needs no vehicle relation:
//! the parrot is REMOVED while it rides and its NBT lives on the player
//! (`gameplay::shoulder`).
//! - `TamableAnimal.feed` heals `healingFactor * food.nutrition()` when the
//!   item has a FOOD component; the port has no nutrition table, so the
//!   default heal is used (documented).
//! - Wolf body armour (equip, repair, absorb, `Wolf`) is ported below; its shear arm
//!   is `interact::attempt_to_shear_equipment` (`Entity.interact`, `Entity`).

use mc_ai::goals::{
    AvoidEntityGoal, BreedGoal, FloatGoal, HurtByTargetGoal, LeapAtTargetGoal,
    LookAtPlayerGoal, MeleeAttackGoal, NearestAttackableTargetGoal, OwnerHurtByTargetGoal,
    OwnerHurtTargetGoal, OwnerTargetRule, PanicGoal, RandomLookAroundGoal, RandomStrollGoal,
    TargetKind, TemptGoal, WaterAvoidingRandomStrollGoal,
};
use mc_ai::world::TamableView;
use mc_ai::goal::reduced_tick_delay;
use mc_ai::{AiAction, Flag, Flags, Goal, GoalCtx, PathMob, RandomSource};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_rules::damage::DamageSource;

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY};
use beichen_player::entity::store::EntData;
use crate::mobs::interact::{self, InteractionResult};

/// `ItemTags.CAT_FOOD` (`Cat`).
fn cat_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:cat_food", i.0)
}

/// `ItemTags.OCELOT_FOOD` (`Ocelot`).
fn ocelot_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:ocelot_food", i.0)
}

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `X.registerGoals()` for the family.
pub fn register_goals(name: &str, mob: &mut MobData) {
    if name == "minecraft:fox" {
        crate::mobs::fox::register_prey_targets(mob);
    }
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    match name {
        // `Wolf.registerGoals` (`Wolf`) — the subset whose goal
        // classes exist in `mc-ai` (see the module docs).
        "minecraft:wolf" => {
            goals.add_goal(1, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(PanicGoal::new(1.5)));
            // `SitWhenOrderedToGoal` (2) and `FollowOwnerGoal` (6) read the generic tamable
            // snapshot (`Wolf`).
            goals.add_goal(2, Box::new(SitWhenOrderedToGoal));
            // `WolfAvoidEntityGoal` (3): a llama scares an untamed wolf away (`Wolf`).
            goals.add_goal(3, Box::new(WolfAvoidLlamaGoal::new()));
            goals.add_goal(4, Box::new(LeapAtTargetGoal::new(0.4)));
            goals.add_goal(5, Box::new(MeleeAttackGoal::new(1.0, true)));
            goals.add_goal(6, Box::new(FollowOwnerGoal::new(1.0, 10.0, 2.0)));
            goals.add_goal(7, Box::new(BreedGoal::new(1.0)));
            goals.add_goal(
                8,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            // `BegGoal` (`Wolf`).
            goals.add_goal(9, Box::new(BegGoal::new(8.0)));
            goals.add_goal(10, Box::new(LookAtPlayerGoal::new(8.0)));
            goals.add_goal(10, Box::new(RandomLookAroundGoal::new()));
            // `OwnerHurtByTargetGoal` (1) and `OwnerHurtTargetGoal` (2) (`Wolf`): a wolf
            // defends its owner and attacks what the owner hits.
            targets.add_goal(1, Box::new(OwnerHurtByTargetGoal::new(OwnerTargetRule::Wolf)));
            targets.add_goal(2, Box::new(OwnerHurtTargetGoal::new(OwnerTargetRule::Wolf)));
            // `HurtByTargetGoal(this).setAlertOthers()` — every same-type mob.
            targets.add_goal(
                3,
                Box::new(HurtByTargetGoal::new(Vec::new()).set_alert_others(None)),
            );
            // `NearestAttackableTargetGoal<>(this, Player.class, 10, true, false, this::isAngryAt)`
            // (`Wolf`): only the player it is angry at (`NeutralMob.isAngryAt`).
            targets.add_goal(
                4,
                Box::new(
                    NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, true, false)
                        .with_neutral_anger(),
                ),
            );
            targets.add_goal(
                7,
                Box::new(NearestAttackableTargetGoal::new(
                    TargetKind::TypeId(type_id("minecraft:skeleton")),
                    false,
                )),
            );
        }
        // `Cat.registerGoals` (`Cat`).
        "minecraft:cat" => {
            goals.add_goal(1, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(PanicGoal::new(1.5)));
            // `SitWhenOrderedToGoal` (2) and `FollowOwnerGoal(1.0, 10, 5)` (6) (`Cat`).
            goals.add_goal(2, Box::new(SitWhenOrderedToGoal));
            goals.add_goal(4, Box::new(TemptGoal::new(0.6, cat_food, true)));
            // `Cat.CatAvoidEntityGoal` (priority 4): untamed cats flee nearby non-crouching
            // survival/adventure players (`NO_CREATIVE_OR_SPECTATOR` is AvoidEntityGoal's default).
            // Registered after TemptGoal so holding raw fish can still lure an untamed cat.
            goals.add_goal(
                4,
                Box::new(
                    AvoidEntityGoal::new(type_id("minecraft:player"), 16.0, 0.8, 1.33)
                        .with_avoid_predicate(cat_avoid_player),
                ),
            );
            goals.add_goal(6, Box::new(FollowOwnerGoal::new(1.0, 10.0, 5.0)));
            goals.add_goal(8, Box::new(LeapAtTargetGoal::new(0.3)));
            goals.add_goal(10, Box::new(BreedGoal::new(0.8)));
            goals.add_goal(
                11,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.8, 1.0000001e-5)),
            );
            goals.add_goal(12, Box::new(LookAtPlayerGoal::new(10.0)));
            // The owner-bed goals: relax on the sleeping owner's bed (3), lie on a bed (5), sit on a
            // block (7). `Cat.registerGoals` (`Cat`).
            crate::mobs::cat::add_goals(goals);
            // `NonTameRandomTargetGoal` (the target's tame state is not in
            // `EntityRef`; the plain goal hunts regardless).
            targets.add_goal(
                1,
                Box::new(NearestAttackableTargetGoal::new(
                    TargetKind::TypeId(type_id("minecraft:rabbit")),
                    false,
                )),
            );
        }
        // `Ocelot.registerGoals` (`Ocelot`).
        "minecraft:ocelot" => {
            goals.add_goal(1, Box::new(FloatGoal::new()));
            goals.add_goal(3, Box::new(TemptGoal::new(0.6, ocelot_food, true)));
            goals.add_goal(7, Box::new(LeapAtTargetGoal::new(0.3)));
            goals.add_goal(9, Box::new(BreedGoal::new(0.8)));
            goals.add_goal(
                10,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.8, 1.0000001e-5)),
            );
            goals.add_goal(11, Box::new(LookAtPlayerGoal::new(10.0)));
            targets.add_goal(
                1,
                Box::new(NearestAttackableTargetGoal::new(
                    TargetKind::TypeId(type_id("minecraft:chicken")),
                    false,
                )),
            );
        }
        // `Fox.registerGoals` (`Fox:...`) — shared goals only.
        "minecraft:fox" => {
            goals.add_goal(0, Box::new(FloatGoal::new()));
            // `Fox.registerGoals` (`Fox`): the panic (2), gated on `!isDefending()` (`Fox`).
            goals.add_goal(2, Box::new(mc_ai::goals::fox::FoxPanicGoal::new(2.2)));
            // `Fox.registerGoals` (`Fox`): the breed (3), a `FoxBreedGoal` (`Fox`) whose start clears both parents.
            goals.add_goal(3, Box::new(mc_ai::goals::fox::FoxBreedGoal::new(1.0)));
            // `Fox.registerGoals` (`Fox`): the player (`AVOID_PLAYERS && !trusts && !isDefending`), the
            // wolf and the polar bear avoiders, each with the default `NO_CREATIVE_OR_SPECTATOR` on the avoid entity.
            goals.add_goal(
                4,
                Box::new(
                    AvoidEntityGoal::new(type_id("minecraft:player"), 16.0, 1.6, 1.4)
                        .with_avoid_predicate(mc_ai::goals::fox::avoid_player),
                ),
            );
            goals.add_goal(
                4,
                Box::new(
                    AvoidEntityGoal::new(type_id("minecraft:wolf"), 8.0, 1.6, 1.4)
                        .with_avoid_predicate(mc_ai::goals::fox::avoid_wolf),
                ),
            );
            goals.add_goal(
                4,
                Box::new(
                    AvoidEntityGoal::new(type_id("minecraft:polar_bear"), 8.0, 1.6, 1.4)
                        .with_avoid_predicate(mc_ai::goals::fox::avoid_polar_bear),
                ),
            );
            // `Fox.registerGoals` (`Fox`): the defend-trusted target goal at target priority 3.
            targets.add_goal(3, Box::new(mc_ai::goals::fox::DefendTrustedTargetGoal::new()));
            // `Fox.registerGoals` (`Fox`): the follow parent (8), gated on `!isDefending()` (`Fox`).
            goals.add_goal(8, Box::new(mc_ai::goals::fox::FoxFollowParentGoal::new(1.25)));
            // `Fox.registerGoals` (`Fox`): the village stroll (9), `FoxStrollThroughVillageGoal(32, 200)`.
            goals.add_goal(9, Box::new(mc_ai::goals::fox::FoxStrollThroughVillageGoal::new(32, 200)));
            goals.add_goal(10, Box::new(LeapAtTargetGoal::new(0.4)));
            goals.add_goal(
                11,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            goals.add_goal(12, Box::new(LookAtPlayerGoal::new(24.0)));
            // `Fox.registerGoals` (`Fox`): the shelter, sleep and perch goals (pounce, stalk,
            // faceplant, search and defend are not ported yet).
            goals.add_goal(6, Box::new(mc_ai::goals::fox::SeekShelterGoal::new(1.25)));
            goals.add_goal(7, Box::new(mc_ai::goals::fox::SleepGoal::new()));
            goals.add_goal(13, Box::new(mc_ai::goals::fox::PerchAndSearchGoal::new()));
            // `Fox.registerGoals` (`Fox`): `new FoxEatBerriesGoal(1.2, 12, 1)` at priority 10.
            goals.add_goal(10, Box::new(mc_ai::goals::fox::FoxEatBerriesGoal::new(1.2, 12, 1)));
            // `Fox.registerGoals` (`Fox`): the faceplant (1), the stalk (5), the pounce (6) and the
            // melee (7).
            goals.add_goal(1, Box::new(mc_ai::goals::fox::FaceplantGoal::new()));
            goals.add_goal(5, Box::new(mc_ai::goals::fox::StalkPreyGoal));
            goals.add_goal(6, Box::new(mc_ai::goals::fox::FoxPounceGoal));
            goals.add_goal(7, Box::new(mc_ai::goals::fox::FoxMeleeAttackGoal::new()));
            // `Fox.registerGoals` (`Fox`): the item search (11).
            goals.add_goal(11, Box::new(mc_ai::goals::fox::FoxSearchForItemsGoal));
        }
        // `Parrot.registerGoals` (`Parrot`).
        "minecraft:parrot" => {
            // `Parrot` ctor (`Parrot`):
            // `this.moveControl = new FlyingMoveControl<>(this, 10, false)`.
            mob.ai.controls.flying_move_control =
                Some(mc_ai::control::FlyingMoveControl::new(10, false));
            // `Parrot.createNavigation` (`Parrot`) is applied by
            // `MobData::new`'s navigation table (a `FlyingPathNavigation`); the
            // `setCanOpenDoors(false)` / `setCanFloat(true)` half is here.
            mob.ai.navigation.set_can_open_doors(false);
            mob.ai.navigation.set_can_float(true);
            goals.add_goal(0, Box::new(PanicGoal::new(1.25)));
            goals.add_goal(0, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(LookAtPlayerGoal::new(8.0)));
            // `SitWhenOrderedToGoal` (2) and `FollowOwnerGoal(1.0, 5, 1)` (2) (`Parrot`).
            goals.add_goal(2, Box::new(SitWhenOrderedToGoal));
            goals.add_goal(2, Box::new(FollowOwnerGoal::new(1.0, 5.0, 1.0)));
            // `ParrotWanderGoal(this, 1.0)` at priority 2 (`Parrot`).
            // Without it a parrot pushed out of its owner's box (the player is
            // a pushEntities pusher, `LivingEntity.aiStep`) never comes
            // back, so `LandOnOwnersShoulderGoal`'s box test never intersects:
            // the shoulder ride stalls and `already_landed` stays false.
            // Oracle evidence for the whole chain: see the WIP commit's message.
            goals.add_goal(2, Box::new(RandomStrollGoal::parrot_flying(0.001)));
            // `LandOnOwnersShoulderGoal` at priority 3 (`Parrot`).
            goals.add_goal(3, Box::new(LandOnOwnersShoulderGoal::new()));
        }
        _ => {}
    }
}

/// The `customServerAiStep` extras for the family. Cat's lying/relaxed
/// cosmetics and Wolf's tail angle are client-side animation state
/// (`Cat:...`, `Wolf:...`); nothing server-visible is left here.
pub fn custom_server_ai_step(
    _mob: &mut MobData,
    _actions: &mut Vec<AiAction>,
    _rng: &mut impl RandomSource,
) {
}

/// `LandOnOwnersShoulderGoal` (`LandOnOwnersShoulderGoal`).
///
/// `canUse`: the owner is an online `ServerPlayer` who is not a spectator, is
/// not flying, is not in water or powder snow, the parrot is not ordered to
/// sit, and `canSitOnShoulder()` (`rideCooldownCounter > 100`). `tick` lands the
/// parrot once its box intersects the owner's.
#[derive(Default)]
pub struct LandOnOwnersShoulderGoal {
    is_sitting_on_shoulder: bool,
}

impl LandOnOwnersShoulderGoal {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Goal for LandOnOwnersShoulderGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = ctx.mob.species.tamable else { return false };
        let Some(uuid) = t.owner else { return false };
        let Some(owner) = ctx.world.owner_view(uuid) else { return false };
        let owner_ok = !owner.spectator && !owner.flying && !owner.in_water && !owner.in_powder_snow;
        !t.ordered_to_sit && owner_ok && ctx.mob.ride_cooldown > SHOULDER_RIDE_COOLDOWN
    }

    /// `isInterruptable` is `!isSittingOnShoulder`.
    fn is_interruptable(&self) -> bool {
        !self.is_sitting_on_shoulder
    }

    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.is_sitting_on_shoulder = false;
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if self.is_sitting_on_shoulder || ctx.mob.in_sitting_pose || ctx.mob.is_leashed {
            return;
        }
        let Some(t) = ctx.mob.species.tamable else { return };
        let Some(uuid) = t.owner else { return };
        let Some(owner) = ctx.world.owner_view(uuid) else { return };
        // `entity.getBoundingBox().intersects(owner.getBoundingBox())`.
        let (ow, oh) = owner.bb;
        let (mx, my) = (ctx.mob.pos.x, ctx.mob.pos.y);
        let (mw, mh) = (ctx.mob.bb_width as f64, ctx.mob.bb_height as f64);
        let intersects = mx + mw as f64 / 2.0 > owner.feet.x - ow as f64 / 2.0
            && mx - mw as f64 / 2.0 < owner.feet.x + ow as f64 / 2.0
            && my + mh as f64 > owner.feet.y
            && my < owner.feet.y + oh as f64
            && ctx.mob.pos.z + mw as f64 / 2.0 > owner.feet.z - ow as f64 / 2.0
            && ctx.mob.pos.z - mw as f64 / 2.0 < owner.feet.z + ow as f64 / 2.0;
        if intersects {
            ctx.actions.push(AiAction::LandOnOwnerShoulder);
            self.is_sitting_on_shoulder = true;
        }
    }
}

/// `ShoulderRidingEntity.RIDE_COOLDOWN` (`ShoulderRidingEntity`).
const SHOULDER_RIDE_COOLDOWN: i32 = 100;

/// `X.mobInteract(player, hand)` for the family.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    let Some(name) = interact::mob_name(server, eid) else {
        return InteractionResult::Pass;
    };
    match name {
        "minecraft:wolf" => wolf_interact(server, player_id, eid, hand),
        "minecraft:cat" => cat_interact(server, player_id, eid, hand),
        "minecraft:ocelot" => ocelot_interact(server, player_id, eid, hand),
        "minecraft:fox" => {
            if interact::held_is_in_tag(server, player_id, hand, "minecraft:fox_food") {
                if let Some(r) = interact::feed_animal(server, player_id, eid, hand, None) {
                    return r;
                }
            }
            if interact::try_golden_dandelion(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            InteractionResult::Pass
        }
        "minecraft:parrot" => parrot_interact(server, player_id, eid, hand),
        _ => InteractionResult::Pass,
    }
}

/// `Wolf.mobInteract` (`Wolf`).
fn wolf_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    let tamed = is_tame_of_player(server, player_id, eid);
    if tamed {
        if interact::held_is_in_tag(server, player_id, hand, "minecraft:wolf_food")
            && health_below_max(server, eid)
        {
            interact::use_player_item(server, player_id, hand);
            heal(server, eid, 2.0);
            return InteractionResult::Success;
        }
        // `!itemStack.is(WOLF_COLLAR_DYES) || !isOwnedBy(player)` (`Wolf`): anything but a
        // collar dye tries the body-armour equip and repair, then the
        // owner's sit toggle.
        if !interact::held_is_in_tag(server, player_id, hand, "minecraft:wolf_collar_dyes") {
            if equip_body_armor(server, player_id, eid, hand)
                || repair_body_armor(server, player_id, eid, hand)
            {
                return InteractionResult::Success;
            }
            toggle_sit(server, eid);
            // `Wolf`: the owner's sit toggle clears the target.
            crate::mobs::set_mob_target(server, eid, None);
            return InteractionResult::Success;
        }
        // `DyeItem` collar colour (`Wolf`); an unchanged colour passes.
        if try_dye_collar(server, player_id, eid, hand) {
            return InteractionResult::Success;
        }
        return InteractionResult::Pass;
    }
    // Untamed and calm: a bone starts the 1-in-3 tame roll. `else if (... && itemStack.is(Items.BONE)
    // && !this.isAngry())` (`Wolf`) — an angry wolf, or one tamed by someone else (the `isTame()`
    // branch above takes it in vanilla), ignores the bone: nothing is consumed and no roll is drawn.
    let stack = interact::held_stack(server, player_id, hand);
    if stack.item.name() == "minecraft:bone" && !is_tame(server, eid) && !wolf_is_angry(server, eid) {
        interact::use_player_item(server, player_id, hand);
        // `Wolf.tryToTame` (`Wolf`): a successful tame stops the navigation, clears the target and
        // orders the wolf to sit (`try_tame`'s `sit`).
        if try_tame(server, player_id, eid, 3, true) {
            crate::mobs::set_mob_target(server, eid, None);
        }
        return InteractionResult::SuccessServer;
    }
    InteractionResult::Pass
}

/// `NeutralMob.isAngry` (`NeutralMob`): the persistent anger end time is set and still in the future.
fn wolf_is_angry(server: &beichen_state::ServerState, eid: i32) -> bool {
    let game_time = server.level(server.entity_level(eid)).world_ticks.game_time();
    interact::mob_ref(server, eid).is_some_and(|m| {
        matches!(&m.variant, MobVariant::Wolf { anger_end_time, .. } if *anger_end_time > 0 && *anger_end_time > game_time)
    })
}

/// `Wolf.mobInteract`'s body-armour equip (`Wolf`): an owned adult wolf with an empty
/// body slot takes a held `body` equippable it may wear (`isEquippableInSlot`, the `allowed_entities`
/// holder set). The worn copy holds one item with a guaranteed drop (`Mob.setItemSlotAndDropWhenKilled`,
/// `Mob`), the held stack is consumed, and the item's equip sound plays
/// (`LivingEntity.onEquipItem`, `LivingEntity`).
fn equip_body_armor(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let held = interact::held_stack(server, player_id, hand);
    if held.is_empty()
        || beichen_menu::equippable_slot_of(&held) != Some(mc_protocol::item::EquipmentSlot::Body)
        || !beichen_menu::equippable_allows_entity(&held, "minecraft:wolf")
    {
        return false;
    }
    let Some(mob) = interact::mob_ref(server, eid) else { return false };
    if mob.age < 0 || !mob.living.equipment[SLOT_BODY].is_empty() {
        return false;
    }
    let equip_sound = beichen_menu::equippable_equip_sound(&held);
    let mut worn = held.clone();
    worn.count = 1;
    if let Some(m) = interact::mob_mut(server, eid) {
        m.living.equipment[SLOT_BODY] = worn;
        m.living.drop_chances[SLOT_BODY] = 2.0;
    }
    interact::use_player_item(server, player_id, hand);
    crate::mobs::broadcast_mob_equipment(server, eid);
    if let Some(sound) = equip_sound {
        interact::play_mob_sound_default(server, eid, &sound);
    }
    true
}

/// `Wolf.mobInteract`'s body-armour repair (`Wolf`): a sitting, owned wolf wearing
/// damaged wolf armour takes one of the armour's `repairable` items (`isValidRepairItem`). The held
/// stack shrinks by one (`itemStack.shrink(1)`, not creative-gated), the armour gains back
/// `(int)(maxDamage * 0.125F)` durability (`setDamageValue(max(0, damage - unit))`), and the repair
/// sound plays.
fn repair_body_armor(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let held = interact::held_stack(server, player_id, hand);
    let Some(mob) = interact::mob_ref(server, eid) else { return false };
    let sitting = matches!(mob.variant, MobVariant::Wolf { sitting: true, .. });
    let armor = &mob.living.equipment[SLOT_BODY];
    if held.is_empty()
        || !sitting
        || !beichen_menu::is_damaged(armor)
        || !beichen_menu::is_valid_repair_item(armor, &held)
    {
        return false;
    }
    let unit = (beichen_menu::max_damage(armor) as f32 * 0.125) as i32;
    let damage = beichen_menu::damage(armor);
    crate::mobs::shrink_hand(server, player_id, hand as i32, 1);
    interact::play_mob_sound_default(server, eid, "minecraft:item.wolf_armor.repair");
    if let Some(m) = interact::mob_mut(server, eid) {
        m.living.equipment[SLOT_BODY].patch.set(mc_data::components::DAMAGE,
            mc_protocol::item::DataComponent::Int((damage - unit).max(0)),
        );
    }
    crate::mobs::broadcast_mob_equipment(server, eid);
    true
}

/// `Wolf.canArmorAbsorb` (`Wolf`): the body slot holds wolf armour and the hit does not
/// bypass wolf armour.
pub fn can_armor_absorb(mob: &MobData, source: &DamageSource<'_>) -> bool {
    mob.type_name() == "minecraft:wolf"
        && mob.living.equipment[SLOT_BODY].item.name() == "minecraft:wolf_armor"
        && !source.is("bypasses_wolf_armor")
}

/// `Wolf.actuallyHurt`'s armour branch (`Wolf`): the body armour takes
/// `Mth.ceil(damage)` durability (`hurtAndBreak`) in place of the hit, and the crackiness sound and
/// armadillo-scute particles play when its crack level changes.
pub fn absorb_hit(server: &mut beichen_state::ServerState, eid: i32, damage: f32) {
    let before = wolf_armor_crackiness(&body_armor(server, eid));
    crate::mobs::hurt_mob_equipment(server, eid, SLOT_BODY, damage.ceil() as i32);
    crate::mobs::broadcast_mob_equipment(server, eid);
    let after = wolf_armor_crackiness(&body_armor(server, eid));
    if before != after {
        interact::play_mob_sound_default(server, eid, "minecraft:item.wolf_armor.crack");
        spawn_crack_particles(server, eid);
    }
}

/// The body slot's stack (`Wolf.getBodyArmorItem`).
fn body_armor(server: &beichen_state::ServerState, eid: i32) -> ItemStack {
    interact::mob_ref(server, eid)
        .map(|m| m.living.equipment[SLOT_BODY].clone())
        .unwrap_or_else(beichen_player::entity::living::empty_stack)
}

/// `Crackiness` levels (`Crackiness`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum CrackLevel {
    None,
    Low,
    Medium,
    High,
}

/// `Crackiness.WOLF_ARMOR` (`Crackiness`, `byDamage`): the level from the remaining
/// durability fraction, with thresholds 0.95 / 0.69 / 0.32. A non-damageable stack is `NONE`.
fn wolf_armor_crackiness(stack: &ItemStack) -> CrackLevel {
    let max = beichen_menu::max_damage(stack);
    if !beichen_menu::is_damageable(stack) {
        return CrackLevel::None;
    }
    let fraction = (max - beichen_menu::damage(stack)) as f32 / max as f32;
    if fraction < 0.32 {
        CrackLevel::High
    } else if fraction < 0.69 {
        CrackLevel::Medium
    } else if fraction < 0.95 {
        CrackLevel::Low
    } else {
        CrackLevel::None
    }
}

/// `level.sendParticles(new ItemParticleOption(ITEM, ARMADILLO_SCUTE), x, y + 1, z, 20, 0.2, 0.1,
/// 0.2, 0.1)` (`Wolf`).
fn spawn_crack_particles(server: &beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let Some(scute) = mc_data::item::Item::from_name("minecraft:armadillo_scute") else { return };
    let options = mc_protocol::metadata::ParticleOptions::named(
        "minecraft:item",
        mc_protocol::metadata::ParticleData::Item(Box::new(mc_protocol::item::ItemStackTemplate {
            item: scute.0 as i32,
            count: 1,
            patch: Default::default(),
        })),
    );
    beichen_combat::fishing::send_particle_options(
        server,
        e.level,
        options,
        Vec3::new(e.pos.x, e.pos.y + 1.0, e.pos.z),
        20,
        Vec3::new(0.2, 0.1, 0.2),
        0.1,
    );
}

/// `Cat.mobInteract` (`Cat`).
fn cat_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    if is_tame(server, eid) {
        if try_dye_collar(server, player_id, eid, hand) {
            return InteractionResult::Success;
        }
        if interact::held_is_in_tag(server, player_id, hand, "minecraft:cat_food")
            && health_below_max(server, eid)
        {
            interact::use_player_item(server, player_id, hand);
            heal(server, eid, 1.0);
            return InteractionResult::Success;
        }
        if is_tame_of_player(server, player_id, eid) {
            toggle_sit(server, eid);
            return InteractionResult::Success;
        }
        return InteractionResult::Pass;
    }
    if interact::held_is_in_tag(server, player_id, hand, "minecraft:cat_food") {
        interact::use_player_item(server, player_id, hand);
        // `Cat.tryToTame` (`Cat`): 1/3, then sit + event 7.
        try_tame(server, player_id, eid, 3, true);
        set_persistence(server, eid);
        return InteractionResult::Success;
    }
    InteractionResult::Pass
}

/// `Ocelot.mobInteract` (`Ocelot`).
fn ocelot_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    let trusting = matches!(
        interact::mob_ref(server, eid).map(|m| &m.variant),
        Some(MobVariant::Ocelot { trusting: true, .. })
    );
    if !trusting && interact::held_is_in_tag(server, player_id, hand, "minecraft:ocelot_food") {
        interact::use_player_item(server, player_id, hand);
        // `random.nextInt(3) == 0` (`Ocelot`) → trusting + entity
        // event 41, else event 40 — the ocelot's own `Entity.random` stream.
        let roll = server
            .entity_random(eid)
            .map(|rng| rng.next_int(3) == 0)
            .unwrap_or(false);
        if roll {
            if let Some(m) = interact::mob_mut(server, eid) {
                if let MobVariant::Ocelot { trusting, .. } = &mut m.variant {
                    *trusting = true;
                }
            }
        }
        crate::entities::broadcast_entity_event(server, eid, if roll { mc_data::entity_event::TRUSTING_SUCCEEDED } else { mc_data::entity_event::TRUSTING_FAILED });
        return InteractionResult::Success;
    }
    InteractionResult::Pass
}

/// `Parrot.mobInteract` (`Parrot`).
fn parrot_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    if !is_tame(server, eid) && interact::held_is_in_tag(server, player_id, hand, "minecraft:parrot_food") {
        interact::use_player_item(server, player_id, hand);
        // `Parrot` — `1.0F + (this.random.nextFloat() -
        // this.random.nextFloat()) * 0.2F`, the parrot's own
        // `Entity.random` stream.
        let pitch = server
            .entity_random(eid)
            .map(|rng| 1.0 + (rng.next_f32() - rng.next_f32()) * 0.2)
            .unwrap_or(1.0);
        interact::play_mob_sound(server, eid, "minecraft:entity.parrot.eat", 1.0, pitch);
        // `random.nextInt(10) == 0` (`Parrot`) → tame + event 7,
        // else event 6.
        try_tame(server, player_id, eid, 10, false);
        return InteractionResult::Success;
    }
    // `itemStack.is(ItemTags.PARROT_POISONOUS_FOOD)` (`Parrot`): a cookie poisons the
    // parrot for 900 ticks and deals `Float.MAX_VALUE`, which kills it outright — unless the parrot
    // is invulnerable, in which case only the poison lands.
    if interact::held_is_in_tag(server, player_id, hand, "minecraft:parrot_poisonous_food") {
        interact::use_player_item(server, player_id, hand);
        if let Some(poison) = mc_rules::effects::MobEffect::from_name("minecraft:poison") {
            let instance = mc_rules::effects::MobEffectInstance::new(poison, 900);
            // A parrot is a mob, so it takes the mob half of `addEffect`.
            crate::mobs::apply_effect_mob(server, eid, instance);
        }
        let creative = server
            .players().players
            .get(&player_id)
            .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
            .unwrap_or(false);
        let invulnerable = server.entity_of(eid).map(|e| e.is_invulnerable()).unwrap_or(false);
        if creative || !invulnerable {
            let source = beichen_combat::health::mk_simple_source("minecraft:player_attack");
            crate::mobs::hurt_mob(server, eid, &source, f32::MAX, Some(player_id));
        }
        return InteractionResult::Success;
    }
    if is_tame_of_player(server, player_id, eid) {
        toggle_sit(server, eid);
        return InteractionResult::Success;
    }
    InteractionResult::Pass
}

/// `DyeItem.interactLivingEntity` for Wolf/Cat collars
/// (`Wolf`, `Cat`).
pub fn try_dye_collar(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = interact::held_stack(server, player_id, hand);
    let Some(dye) = interact::dye_index(stack.item.name()) else {
        return false;
    };
    let (wolf, cat) = (
        interact::held_is_in_tag(server, player_id, hand, "minecraft:wolf_collar_dyes"),
        interact::held_is_in_tag(server, player_id, hand, "minecraft:cat_collar_dyes"),
    );
    if wolf && is_tame_of_player(server, player_id, eid) {
        if let Some(m) = interact::mob_mut(server, eid) {
            if let MobVariant::Wolf { collar, .. } = &mut m.variant {
                if *collar != dye {
                    *collar = dye;
                    push_collar_meta(server, eid, dye);
                    interact::use_player_item(server, player_id, hand);
                    return true;
                }
            }
        }
    }
    if cat && is_tame_of_player(server, player_id, eid) {
        if let Some(m) = interact::mob_mut(server, eid) {
            if let MobVariant::Cat { collar, .. } = &mut m.variant {
                if *collar != dye {
                    *collar = dye;
                    push_collar_meta(server, eid, dye);
                    interact::use_player_item(server, player_id, hand);
                    return true;
                }
            }
        }
    }
    false
}

/// The collar-colour synched write: Wolf `DATA_COLLAR_COLOR` metadata 21 and Cat
/// `DATA_COLLAR_COLOR` metadata 23, both INT (`Wolf`, `Cat`;
/// indices from the 26.2 class chains in `entity_data.json`, the same ids
/// `living.rs` `MobVariant::Wolf`/`Cat` emit at spawn).
fn push_collar_meta(server: &mut beichen_state::ServerState, eid: i32, color: u8) {
    let idx = match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Wolf { .. }) => 21,
        Some(MobVariant::Cat { .. }) => 23,
        _ => return,
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            idx,
            mc_protocol::metadata::EntityDataValue::Int(color as i32),
        ));
    }
}

/// `TamableAnimal.isTame()` (`TamableAnimal`).
fn is_tame(server: &beichen_state::ServerState, eid: i32) -> bool {
    interact::mob_ref(server, eid).is_some_and(interact::is_tame)
}

/// `TamableAnimal.isOwnedBy(player)`.
pub fn is_tame_of_player(server: &beichen_state::ServerState, player_id: i32, eid: i32) -> bool {
    let Some(uuid) = server.players().players.get(&player_id).map(|p| p.identity.uuid) else { return false };
    interact::mob_ref(server, eid).is_some_and(|m| match &m.variant {
        MobVariant::Wolf { tame, owner, .. }
        | MobVariant::Cat { tame, owner, .. }
        | MobVariant::Parrot { tame, owner, .. } => *tame && *owner == Some(uuid),
        _ => false,
    })
}

/// `tryToTame`'s 1-in-`chance` roll (`Wolf`, `Cat`,
/// `Parrot`): success tames and broadcasts entity event 7,
/// failure broadcasts 6. Returns whether the roll tamed.
fn try_tame(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, chance: i32, sit: bool) -> bool {
    // The tame roll is `this.random.nextInt(chance) == 0` (e.g.
    // `Cat`) — the mob's own `Entity.random` stream.
    let success = server
        .entity_random(eid)
        .map(|rng| rng.next_int(chance) == 0)
        .unwrap_or(false);
    if success {
        let owner = server.players().players.get(&player_id).map(|p| p.identity.uuid);
        interact::set_owner(server, eid, owner);
        // `setOrderedToSit(true)` after the tame: `Wolf.tryToTame` (`Wolf`) and the cat's
        // (`Cat`); the wolf also stops its navigation (`Wolf`).
        if sit && let Some(m) = interact::mob_mut(server, eid) {
            match &mut m.variant {
                MobVariant::Cat { sitting, .. } => *sitting = true,
                MobVariant::Wolf { sitting, .. } => {
                    *sitting = true;
                    m.ai.navigation.stop();
                }
                _ => {}
            }
        }
        if let Some(m) = interact::mob_mut(server, eid) {
            m.persistence_required = true;
        }
        // `TamableAnimal.tame` → `TAME_ANIMAL.trigger` (`TamableAnimal`).
        beichen_gameplay_world::advancements::tamed(server, player_id, eid);
    }
    crate::entities::broadcast_entity_event(server, eid, if success { mc_data::entity_event::TAMING_SUCCEEDED } else { mc_data::entity_event::TAMING_FAILED });
    success
}

/// `TamableAnimal.setPersistenceRequired()` after a feeding interaction.
fn set_persistence(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(m) = interact::mob_mut(server, eid) {
        m.persistence_required = true;
    }
}

/// Owner sit toggle: `setOrderedToSit(!isOrderedToSit())` (`Wolf`).
fn toggle_sit(server: &mut beichen_state::ServerState, eid: i32) {
    interact::toggle_sitting(server, eid);
}

/// `LivingEntity.getHealth() < getMaxHealth()`.
fn health_below_max(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    interact::mob_mut(server, eid).is_some_and(|m| m.living.health < m.living.max_health())
}

/// The `TamableAnimal` fields a pet goal reads, for every tamed species of this family:
/// `isTame()`, `getOwnerUUID()`, `isOrderedToSit()` (`TamableAnimal`).
/// One function for wolf, cat, ocelot, fox and parrot, so a goal written against `TamableView`
/// works for all of them without a per-species `GoalCtx`.
pub fn fill_tamable(state: &mut PathMob, mob: &MobData, is_passenger: bool) {
    let (tame, owner, ordered_to_sit) = match &mob.variant {
        MobVariant::Wolf { tame, owner, sitting, .. } => (*tame, *owner, *sitting),
        MobVariant::Cat { tame, owner, sitting, .. } => (*tame, *owner, *sitting),
        MobVariant::Parrot { tame, owner, sitting, .. } => (*tame, *owner, *sitting),
        _ => return,
    };
    // `TamableAnimal.unableToMoveToOwner` (`TamableAnimal`): sitting, riding, or leashed.
    let unable_to_move_to_owner = ordered_to_sit || is_passenger || mob.leash.is_some();
    state.species.tamable = Some(TamableView {
        tame,
        owner: owner.map(|u| u.as_u128()),
        ordered_to_sit,
        unable_to_move_to_owner,
    });
    // `TamableAnimal.isInSittingPose()` — the sitting flag doubles as the pose
    // while sitting (`TamableAnimal` `setInSittingPose`).
    state.in_sitting_pose = match &mob.variant {
        MobVariant::Wolf { sitting, .. }
        | MobVariant::Cat { sitting, .. }
        | MobVariant::Parrot { sitting, .. } => *sitting,
        _ => false,
    };
}

/// `LivingEntity.heal(amount)`.
fn heal(server: &mut beichen_state::ServerState, eid: i32, amount: f32) {
    if let Some(m) = interact::mob_mut(server, eid) {
        let max = m.living.max_health();
        m.living.health = (m.living.health + amount).min(max);
    }
}

/// `X.getBreedOffspring` type for the family (`EntityType.<X>` per type).
pub fn offspring_type(name: &str) -> Option<&'static str> {
    match name {
        "minecraft:wolf" => Some("minecraft:wolf"),
        "minecraft:cat" => Some("minecraft:cat"),
        "minecraft:ocelot" => Some("minecraft:ocelot"),
        "minecraft:fox" => Some("minecraft:fox"),
        "minecraft:parrot" => Some("minecraft:parrot"),
        _ => None,
    }
}

/// `Wolf.isFood` (`Wolf`): the stack is in `minecraft:wolf_food`.
fn wolf_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:wolf_food", i.0)
}

/// `Vec3.distanceToSqr` between two feet positions.
fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

// ---------------------------------------------------------------------------
// The shared tamable goals: `SitWhenOrderedToGoal`, `FollowOwnerGoal`, `BegGoal`.
//
// Each reads the generic `TamableView` filled by [`fill_tamable`], so one implementation serves
// wolf, cat and parrot. The owner is reached through `MobWorld::owner_view`.
// ---------------------------------------------------------------------------

/// `SitWhenOrderedToGoal` (`SitWhenOrderedToGoal`): a tamed pet ordered to sit stays put and
/// shows the sitting pose; it stands up when the order clears.
pub struct SitWhenOrderedToGoal;

impl Goal for SitWhenOrderedToGoal {
    /// `SitWhenOrderedToGoal.canUse`: ordered to sit, or tamed and idle on the ground — and not
    /// while swimming or airborne, and not while the owner is nearby and recently hurt.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = ctx.mob.species.tamable else { return false };
        let ordered = t.ordered_to_sit;
        if !ordered && !t.tame {
            return false;
        }
        if ctx.mob.in_water || !ctx.mob.on_ground {
            return false;
        }
        let Some(uuid) = t.owner else { return true };
        // `owner == null || owner.level() != mob.level()` → true (`SitWhenOrderedToGoal`):
        // an owner in another level, or none online, is `owner_view` None.
        let Some(owner) = ctx.world.owner_view(uuid) else { return true };
        // `distanceToSqr(owner) < 144.0 && owner.getLastHurtByMob() != null ? false : orderedToSit`
        // (`SitWhenOrderedToGoal`).
        let near = dist_sqr(ctx.mob.pos, owner.feet) < 144.0;
        if near && owner.last_hurt_by_mob.is_some() {
            return false;
        }
        ordered
    }

    /// `SitWhenOrderedToGoal.canContinueToUse`: the order still holds.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.species.tamable.is_some_and(|t| t.ordered_to_sit)
    }

    /// `SitWhenOrderedToGoal.start`: stop, then sit.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
        ctx.actions.push(AiAction::SetPetSittingPose(true));
    }

    /// `SitWhenOrderedToGoal.stop`: stand up.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetPetSittingPose(false));
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Jump])
    }
}

/// `FollowOwnerGoal` (`FollowOwnerGoal`): a tamed pet that is not ordered to sit walks to its
/// owner, teleporting when the owner is 12 blocks or more away.
pub struct FollowOwnerGoal {
    speed: f64,
    start_distance: f32,
    stop_distance: f32,
    owner: Option<u128>,
    time_to_recalc_path: i32,
}

impl FollowOwnerGoal {
    pub fn new(speed: f64, start_distance: f32, stop_distance: f32) -> Self {
        Self { speed, start_distance, stop_distance, owner: None, time_to_recalc_path: 0 }
    }
}

/// `TamableAnimal.shouldTryTeleportToOwner` (`TamableAnimal`): `distSqr >= 144`.
const TELEPORT_DISTANCE_SQR: f64 = 144.0;

impl Goal for FollowOwnerGoal {
    /// `FollowOwnerGoal.canUse`: an owner exists, the pet can move to it, and it is beyond the
    /// start distance.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = ctx.mob.species.tamable else { return false };
        let Some(uuid) = t.owner else { return false };
        // `unableToMoveToOwner` (`TamableAnimal`): sitting, riding, leashed, or an owner who is
        // a spectator (`getOwner().isSpectator()`).
        if t.unable_to_move_to_owner {
            return false;
        }
        let Some(owner) = ctx.world.owner_view(uuid) else { return false };
        if owner.spectator {
            return false;
        }
        if dist_sqr(ctx.mob.pos, owner.feet) < (self.start_distance as f64) * (self.start_distance as f64) {
            return false;
        }
        self.owner = Some(uuid);
        true
    }

    /// `FollowOwnerGoal.canContinueToUse`: still walking, owner still out of the stop distance.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.nav.is_done() {
            return false;
        }
        let Some(t) = ctx.mob.species.tamable else { return false };
        let Some(owner) = self.owner.and_then(|u| ctx.world.owner_view(u)) else { return false };
        if t.unable_to_move_to_owner || owner.spectator {
            return false;
        }
        let stop = (self.stop_distance as f64) * (self.stop_distance as f64);
        dist_sqr(ctx.mob.pos, owner.feet) > stop
    }

    /// `FollowOwnerGoal.start`: drop the path recalc counter (the WATER pathfinding malus override
    /// is not modelled: the port's pets already path through water).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.time_to_recalc_path = 0;
        let _ = ctx;
    }

    /// `FollowOwnerGoal.stop`: forget the owner and drop the path.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.owner = None;
        ctx.nav.stop();
    }

    /// `FollowOwnerGoal.tick` (`FollowOwnerGoal`): look at the owner unless it is far
    /// enough to teleport to, then every `adjustedTickDelay(10)` either teleport to it or path to it.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(owner) = self.owner.and_then(|u| ctx.world.owner_view(u)) else { return };
        let far = dist_sqr(ctx.mob.pos, owner.feet) >= TELEPORT_DISTANCE_SQR;
        if !far {
            ctx.controls.look_control.set_look_at(
                owner.feet.x,
                owner.feet.y + owner_eye_height(&owner),
                owner.feet.z,
                10.0,
                ctx.mob.max_head_x_rot,
            );
        }
        self.time_to_recalc_path -= 1;
        if self.time_to_recalc_path > 0 {
            return;
        }
        self.time_to_recalc_path = reduced_tick_delay(10);
        if far {
            ctx.actions.push(AiAction::PetTeleportToOwner);
        } else {
            ctx.nav.move_to_xyz(
                ctx.world,
                ctx.mob,
                owner.feet.x,
                owner.feet.y,
                owner.feet.z,
                self.speed,
            );
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}

/// `BegGoal` (`BegGoal`): an untamed or tamed wolf looks at a nearby player holding a bone or
/// wolf food, and `isInterested` turns on so the client plays the begging head tilt.
pub struct BegGoal {
    look_distance: f32,
    player: Option<i32>,
    look_time: i32,
}

impl BegGoal {
    pub fn new(look_distance: f32) -> Self {
        Self { look_distance, player: None, look_time: 0 }
    }

    /// `BegGoal.playerHoldingInteresting`: a bone or `Wolf.isFood` in either hand.
    fn holding_interesting(ctx: &GoalCtx<'_>, player: i32) -> bool {
        ctx.world.entity_ref(player).is_some_and(|p| {
            p.main_hand.name() == "minecraft:bone"
                || wolf_food(p.main_hand)
                || p.off_hand.name() == "minecraft:bone"
                || wolf_food(p.off_hand)
        })
    }
}

impl Goal for BegGoal {
    /// `BegGoal.canUse`: the nearest player inside the look range holds something interesting.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let range = self.look_distance as f64;
        let Some(p) = ctx
            .world
            .nearby_players(ctx.mob.pos, range)
            .into_iter()
            .filter(|p| p.is_alive && !p.is_spectator)
            .min_by(|a, b| {
                let (da, db) = (dist_sqr(ctx.mob.pos, a.pos), dist_sqr(ctx.mob.pos, b.pos));
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
        else {
            return false;
        };
        if dist_sqr(ctx.mob.pos, p.pos) > range * range || !Self::holding_interesting(ctx, p.id) {
            return false;
        }
        self.player = Some(p.id);
        true
    }

    /// `BegGoal.canContinueToUse`: the player is alive, still in range, and the look time holds.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(player) = self.player.and_then(|id| ctx.world.entity_ref(id)) else { return false };
        if !player.is_alive {
            return false;
        }
        let range = self.look_distance as f64;
        if dist_sqr(ctx.mob.pos, player.pos) > range * range {
            return false;
        }
        self.look_time > 0 && Self::holding_interesting(ctx, player.id)
    }

    /// `BegGoal.start`: raise the interested flag and roll the look time (`40 + nextInt(40)`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetPetInterested(true));
        self.look_time = reduced_tick_delay(40 + ctx.random.next_int(40));
    }

    /// `BegGoal.stop`: lower the flag and forget the player.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetPetInterested(false));
        self.player = None;
    }

    /// `BegGoal.tick`: look at the player's eyes, then spend a look tick.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(player) = self.player.and_then(|id| ctx.world.entity_ref(id)) else { return };
        ctx.controls.look_control.set_look_at(
            player.pos.x,
            player.eye_y,
            player.pos.z,
            10.0,
            ctx.mob.max_head_x_rot,
        );
        self.look_time -= 1;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

/// Applies the shared tamable `AiAction`s for wolf, cat and parrot: the sitting-pose bit in
/// `DATA_FLAGS_ID` (metadata 18, `TamableAnimal`), the wolf's `DATA_INTERESTED_ID`
/// (metadata 20), and `tryToTeleportToOwner` (`TamableAnimal`). A state write pushes
/// metadata only when the value changes, as `SynchedEntityData.set` does.
pub fn apply_action(server: &mut beichen_state::ServerState, eid: i32, action: &AiAction) {
    match action {
        AiAction::SetPetSittingPose(v) => set_pet_sitting_pose(server, eid, *v),
        AiAction::SetPetInterested(v) => set_pet_interested(server, eid, *v),
        AiAction::PetTeleportToOwner => teleport_to_owner(server, eid),
        _ => {}
    }
}

/// `TamableAnimal.setInSittingPose`: rewrite the flags byte with bit `0x01` from the pose and bit
/// `0x04` from tame (`TamableAnimal`). The cat keeps the pose apart from the
/// ordered-to-sit flag; for wolf and parrot the ordered flag is the pose. No packet goes out when
/// the byte is unchanged, as `SynchedEntityData.set` drops equal values.
fn set_pet_sitting_pose(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let bits = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let (was_pose, tame) = match &mut mob.variant {
            MobVariant::Wolf { sitting, tame, .. } | MobVariant::Parrot { sitting, tame, .. } => {
                (*sitting, *tame)
            }
            MobVariant::Cat { sitting, tame, sitting_pose, .. } => {
                let was = *sitting_pose;
                *sitting_pose = value;
                (*sitting || was, *tame)
            }
            _ => return,
        };
        let _ = was_pose;
        (if value { 1 } else { 0 }) | (if tame { 4 } else { 0 })
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18,
            mc_protocol::metadata::EntityDataValue::Byte(bits),
        ));
    }
}

/// `Wolf.setIsInterested` — `DATA_INTERESTED_ID` (metadata 20).
fn set_pet_interested(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let changed = match server.entity_of_mut(eid) {
        Some(e) => match &mut e.data {
            EntData::Mob(mob) => match &mut mob.variant {
                MobVariant::Wolf { interested, .. } => {
                    let change = *interested != value;
                    *interested = value;
                    change
                }
                _ => false,
            },
            _ => false,
        },
        None => false,
    };
    if changed {
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                20,
                mc_protocol::metadata::EntityDataValue::Boolean(value),
            ));
        }
    }
}

/// `TamableAnimal.teleportToOwner` (`TamableAnimal`): up to 10 attempts at an offset of
/// ±3 horizontally (at least 2 on one axis) and ±1 vertically around the owner's block, taking the
/// first spot the pet can stand on.
fn teleport_to_owner(server: &mut beichen_state::ServerState, eid: i32) {
    let owner_uuid = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => match &mob.variant {
            MobVariant::Wolf { owner, .. } | MobVariant::Cat { owner, .. } | MobVariant::Parrot { owner, .. } => {
                owner.map(|u| u.as_u128())
            }
            _ => None,
        },
        _ => None,
    };
    let Some(uuid) = owner_uuid else { return };
    let Some(owner_pos) = server
        .players().players
        .values()
        .find(|p| p.identity.uuid.as_u128() == uuid)
        .map(|p| p.pos)
    else {
        return;
    };
    let (ox, oy, oz) = (
        owner_pos.x.floor() as i32,
        owner_pos.y.floor() as i32,
        owner_pos.z.floor() as i32,
    );
    let level = server.entity_level(eid);
    // `Parrot.canFlyToOwner` is true (`Parrot`); the wolf and cat keep the base `false`
    // (`TamableAnimal`).
    let can_fly_to_owner = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(mob)) if matches!(mob.variant, MobVariant::Parrot { .. })
    );
    for _ in 0..10 {
        let (xd, zd) = {
            let Some(e) = server.entity_of_mut(eid) else { return };
            (e.random.next_int(7) - 3, e.random.next_int(7) - 3)
        };
        if xd.abs() < 2 && zd.abs() < 2 {
            continue;
        }
        let yd = {
            let Some(e) = server.entity_of_mut(eid) else { return };
            e.random.next_int(3) - 1
        };
        let (x, y, z) = (ox + xd, oy + yd, oz + zd);
        if !can_teleport_to(server, eid, level, BlockPos::new(x, y, z), can_fly_to_owner) {
            continue;
        }
        // `snapTo(x + 0.5, y, z + 0.5, ...)` (`TamableAnimal`): the feet land on the block's floor, and the
        // store position is the box centre.
        if let Some(e) = server.entity_of_mut(eid) {
            let half_h = match &e.data {
                EntData::Mob(mob) => f64::from(mob.dims().1) / 2.0,
                _ => 0.0,
            };
            e.pos = Vec3::new(x as f64 + 0.5, y as f64 + half_h, z as f64 + 0.5);
            if let EntData::Mob(mob) = &mut e.data {
                mob.ai.navigation.stop();
            }
        }
        return;
    }
}


/// `TamableAnimal.canTeleportTo` (`TamableAnimal`): the target's static path
/// type is `WALKABLE` (an open cell over a solid floor — an air, water or lava floor reads `OPEN`,
/// `WalkNodeEvaluator`), the floor is not a leaves block unless the pet flies to its owner
/// and `level.noCollision(this, box.move(delta))`: the pet's box moved by the block delta
/// meets no block collision, no hard-collidable entity and no world border.
fn can_teleport_to(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    can_fly_to_owner: bool,
) -> bool {
    let (moved, src_x, src_z) = {
        let Some(e) = server.entity_of(eid) else { return false };
        let EntData::Mob(mob) = &e.data else { return false };
        let world = &server.level(level).world;
        let view = crate::mobs::SimpleMobWorld { world, game_time: 0, rng: mc_ai::SimpleRng::new(0) };
        let feet = e.feet_pos();
        let here = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
        let mut ctx = mc_ai::pathfinder::PathfindingContext::new(&view, here);
        if mc_ai::pathfinder::get_path_type_static(&mut ctx, pos.x, pos.y, pos.z)
            != mc_ai::pathfinder::PathType::Walkable
        {
            return false;
        }
        let floor = world.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z));
        if !can_fly_to_owner && floor.block().name().ends_with("_leaves") {
            return false;
        }
        let (w, h) = mob.dims();
        let (w, h) = (f64::from(w), f64::from(h));
        let (dx, dy, dz) = (f64::from(pos.x - here.x), f64::from(pos.y - here.y), f64::from(pos.z - here.z));
        let moved = mc_data::math::Aabb::new(
            feet.x - w / 2.0 + dx,
            feet.y + dy,
            feet.z - w / 2.0 + dz,
            feet.x + w / 2.0 + dx,
            feet.y + h + dy,
            feet.z + w / 2.0 + dz,
        );
        (moved, feet.x, feet.z)
    };
    // `CollisionGetter.noCollision(entity, box)` (`CollisionGetter`): block shapes, then
    // `getEntityCollisions`, then the border shape.
    if !crate::spawning::no_collision(server, level, moved) {
        return false;
    }
    if border_blocks(server, level, src_x, src_z, moved) {
        return false;
    }
    !hard_collidable_entity_in(server, level, eid, moved)
}

/// `CollisionGetter.noBorderCollision(entity, box)` (`CollisionGetter`): the border's collision shape —
/// everything outside its footprint — counts only when `WorldBorder.isInsideCloseToBorder(source, box)` holds
/// (`WorldBorder`), which reads the SOURCE's position (`source.getX()/getZ()`, here the pet's current feet)
/// and the box's size; a pet in the middle of the level, or one far outside the wall, is never border-blocked. The shape
/// is then tested against the moved box (`Shapes.joinIsNotEmpty(border, Shapes.create(aabb), AND)`). A zero-width
/// footprint makes no shape (`Shapes.box` is empty, `Shapes`).
fn border_blocks(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, src_x: f64, src_z: f64, moved: mc_data::math::Aabb) -> bool {
    let bounds = server.level(level).border.bounds();
    if !bounds.is_inside_close_to_border(src_x, src_z, moved.max_x - moved.min_x, moved.max_z - moved.min_z) {
        return false;
    }
    let (x0, z0, x1, z1) = bounds.collision_footprint();
    if x1 - x0 < 1.0e-7 || z1 - z0 < 1.0e-7 {
        return false;
    }
    moved.min_x < x0 || moved.max_x > x1 || moved.min_z < z0 || moved.max_z > z1
}

/// `EntityGetter.getEntityCollisions` (`EntityGetter`) for `source`: whether a hard-collidable entity — a
/// boat, a living shulker or an adult happy ghast on its still timeout (`Entity.canBeCollidedWith`) — has a box meeting
/// `area`. The same predicate `ShulkerBoxBlock.canOpen`'s lid check uses.
fn hard_collidable_entity_in(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, source: i32, area: mc_data::math::Aabb) -> bool {
    use mc_physics::AabbExt;
    let area = area.inflated_uniform(1.0e-7);
    let entities = &mut server.level_mut(level).entities;
    let mut candidates = Vec::new();
    entities.nearby_entity_eids(area, &mut candidates);
    candidates.into_iter().filter(|&id| id != source).filter_map(|id| entities.get(id)).any(|e| {
        if e.removed {
            return false;
        }
        let solid = match &e.data {
            EntData::Boat(_) => true,
            EntData::Mob(m) if m.living.health > 0.0 => match m.variant {
                MobVariant::Shulker { .. } => true,
                MobVariant::HappyGhast { .. } => m.age >= 0 && crate::mobs::happy_ghast::is_on_still_timeout(m),
                _ => false,
            },
            _ => false,
        };
        solid && beichen_gameplay_world::piston_entities::store_box(e).intersects(&area)
    })
}

/// `Parrot.MOB_SOUND_MAP` (`Parrot`): every mob a parrot can imitate and the sound it
/// plays. `HAPPY_GHAST` maps to `SoundEvents.EMPTY`, so a happy ghast is imitable but silent.
const PARROT_IMITATIONS: &[(&str, &str)] = &[
    ("minecraft:blaze", "minecraft:entity.parrot.imitate.blaze"),
    ("minecraft:bogged", "minecraft:entity.parrot.imitate.bogged"),
    ("minecraft:breeze", "minecraft:entity.parrot.imitate.breeze"),
    ("minecraft:camel_husk", "minecraft:entity.parrot.imitate.camel_husk"),
    ("minecraft:cave_spider", "minecraft:entity.parrot.imitate.spider"),
    ("minecraft:creaking", "minecraft:entity.parrot.imitate.creaking"),
    ("minecraft:creeper", "minecraft:entity.parrot.imitate.creeper"),
    ("minecraft:drowned", "minecraft:entity.parrot.imitate.drowned"),
    ("minecraft:elder_guardian", "minecraft:entity.parrot.imitate.elder_guardian"),
    ("minecraft:ender_dragon", "minecraft:entity.parrot.imitate.ender_dragon"),
    ("minecraft:endermite", "minecraft:entity.parrot.imitate.endermite"),
    ("minecraft:evoker", "minecraft:entity.parrot.imitate.evoker"),
    ("minecraft:ghast", "minecraft:entity.parrot.imitate.ghast"),
    ("minecraft:guardian", "minecraft:entity.parrot.imitate.guardian"),
    ("minecraft:hoglin", "minecraft:entity.parrot.imitate.hoglin"),
    ("minecraft:husk", "minecraft:entity.parrot.imitate.husk"),
    ("minecraft:illusioner", "minecraft:entity.parrot.imitate.illusioner"),
    ("minecraft:magma_cube", "minecraft:entity.parrot.imitate.magma_cube"),
    ("minecraft:parched", "minecraft:entity.parrot.imitate.parched"),
    ("minecraft:phantom", "minecraft:entity.parrot.imitate.phantom"),
    ("minecraft:piglin", "minecraft:entity.parrot.imitate.piglin"),
    ("minecraft:piglin_brute", "minecraft:entity.parrot.imitate.piglin_brute"),
    ("minecraft:pillager", "minecraft:entity.parrot.imitate.pillager"),
    ("minecraft:ravager", "minecraft:entity.parrot.imitate.ravager"),
    ("minecraft:shulker", "minecraft:entity.parrot.imitate.shulker"),
    ("minecraft:silverfish", "minecraft:entity.parrot.imitate.silverfish"),
    ("minecraft:skeleton", "minecraft:entity.parrot.imitate.skeleton"),
    ("minecraft:slime", "minecraft:entity.parrot.imitate.slime"),
    ("minecraft:spider", "minecraft:entity.parrot.imitate.spider"),
    ("minecraft:stray", "minecraft:entity.parrot.imitate.stray"),
    ("minecraft:vex", "minecraft:entity.parrot.imitate.vex"),
    ("minecraft:vindicator", "minecraft:entity.parrot.imitate.vindicator"),
    ("minecraft:warden", "minecraft:entity.parrot.imitate.warden"),
    ("minecraft:witch", "minecraft:entity.parrot.imitate.witch"),
    ("minecraft:wither", "minecraft:entity.parrot.imitate.wither"),
    ("minecraft:wither_skeleton", "minecraft:entity.parrot.imitate.wither_skeleton"),
    ("minecraft:zoglin", "minecraft:entity.parrot.imitate.zoglin"),
    ("minecraft:zombie", "minecraft:entity.parrot.imitate.zombie"),
    ("minecraft:zombie_horse", "minecraft:entity.parrot.imitate.zombie_horse"),
    ("minecraft:zombie_nautilus", "minecraft:entity.parrot.imitate.zombie_nautilus"),
    ("minecraft:zombie_villager", "minecraft:entity.parrot.imitate.zombie_villager"),
];

/// `Parrot.getAmbient`'s map-key pick (`Parrot`): `keys.get(random
/// .nextInt(keys.size()))` over the imitation table in its iteration order. The
/// table is a `HashMap` in vanilla, so the order is the Java hash order — the
/// port's table order is the documented stand-in (`PARROT_IMITATIONS`), and the
/// pick is clamped so a stray draw cannot panic.
pub fn imitation_sound_at(pick: i32) -> &'static str {
    let i = (pick.rem_euclid(PARROT_IMITATIONS.len() as i32)) as usize;
    PARROT_IMITATIONS[i].1
}

/// `Parrot.getImitatedSound` (`Parrot`): the imitated sound, `PARROT_AMBIENT` for a
/// type outside the map.
fn imitated_sound(type_name: &str) -> &'static str {
    PARROT_IMITATIONS
        .iter()
        .find(|(mob, _)| *mob == type_name)
        .map(|(_, sound)| *sound)
        .unwrap_or("minecraft:entity.parrot.ambient")
}

/// `Parrot.getPitch` (`Parrot`): `(nextFloat() - nextFloat()) * 0.2 + 1`, drawn from
/// the parrot's own random.
fn imitated_pitch(rng: &mut mc_random::GameRng) -> f32 {
    (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0
}

/// `Parrot.imitateNearbyMobs` (`Parrot`), called from `Parrot.aiStep`'s 1-in-400 roll
/// (`Parrot`) and from a shoulder parrot's 1-in-200 roll (`ServerPlayer`): a living,
/// non-silent `entity` (the parrot, or the player carrying it) passes a second `random.nextInt(2) == 0` roll
///  — so a free parrot imitates 1 tick in 800 — then picks a random mob within 20 blocks that
/// maps to an imitated sound (`NOT_PARROT_PREDICATE`), silent ones included; a silent pick plays nothing
/// . The sound plays at 0.7 volume. Returns whether a sound was played, which is what the vanilla
/// function returns.
///
/// The caller owns the "did it look like a parrot" check and its own roll, since both read the level's
/// random in the caller's order.
pub fn imitate_nearby_mobs(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    // The origin is the parrot (a store mob) or the player carrying it: the box centre for the 20-block search,
    // the feet (`Entity.getX/Y/Z`) for the sound.
    let (pos, at, level, silent) = if let Some(p) = server.players().players.get(&eid) {
        if p.dead {
            return false;
        }
        // `Player.getBoundingBox()` centre: 0.9 above the feet.
        (Vec3::new(p.pos.x, p.pos.y + 0.9, p.pos.z), p.pos, p.level, false)
    } else {
        let Some(e) = server.entity_of(eid) else { return false };
        // `Entity.isAlive()` is `!isRemoved()` plus the living dead flag (`LivingEntity.isAlive`).
        if e.removed || matches!(&e.data, EntData::Mob(m) if m.living.dead) {
            return false;
        }
        // `Entity.isSilent()` — `Entity.silent` (`Entity`), on the entity, not the living state.
        (e.pos, e.feet_pos(), e.level, e.silent)
    };
    if silent {
        return false;
    }
    // `random.nextInt(2) == 0` (`Parrot`), the level's own stream.
    if server.game_rng().next_int(2) != 0 {
        return false;
    }
    // `random.nextInt(mobs.size())` over `level.getEntitiesOfClass(Mob, box.inflate(20), NOT_PARROT)`:
    // the candidates are the imitable types only, in entity-store order.
    let candidates: Vec<i32> = {
        let world = server.level(level);
        world
            .entities
            .iter()
            .filter(|e| {
                !e.removed
                    && matches!(&e.data, EntData::Mob(m) if
                        PARROT_IMITATIONS.iter().any(|(n, _)| *n == m.type_name()))
                    && {
                        let (dx, dy, dz) = (e.pos.x - pos.x, e.pos.y - pos.y, e.pos.z - pos.z);
                        dx * dx + dy * dy + dz * dz <= 400.0
                    }
            })
            .map(|e| e.eid)
            .collect()
    };
    if candidates.is_empty() {
        return false;
    }
    let pick = server.game_rng().next_int(candidates.len() as i32) as usize;
    let Some(mob) = server.entity_of(candidates[pick]) else { return false };
    // `if (!mob.isSilent())` (`Parrot`): a silent pick plays nothing and reports failure.
    if mob.silent {
        return false;
    }
    let EntData::Mob(m) = &mob.data else { return false };
    let sound = imitated_sound(m.type_name());
    // `getPitch(random)` with the same `level.getRandom()` (`Parrot`), drawn before the sound plays.
    let pitch = imitated_pitch(&mut server.game_rng());
    // `Parrot.imitateNearbyMobs` (`Parrot`): the sound plays at the
    // PARROT with its own `getSoundSource()` (`Parrot` = NEUTRAL),
    // not the imitated mob's.
    let source = crate::entities::entity_sound_source(server, eid);
    crate::entities::broadcast_sound(server, level, sound, at, source, 0.7, pitch);
    true
}

/// `Parrot.aiStep`'s head (`Parrot`): clear a jukebox link that went stale (the block is
/// gone or the parrot drifted past 3.46 blocks — the client drives the dance from the 1010 level
/// event, so nothing else is server-side here), then with probability 1/400 try to imitate a nearby mob
/// ([`imitate_nearby_mobs`] flips its own coin first, so a sound plays 1 tick in 800).
pub fn parrot_ai_step_preamble(server: &mut beichen_state::ServerState, eid: i32) {
    // `ShoulderRidingEntity.tick`'s `rideCooldownCounter++`
    // (`ShoulderRidingEntity`), before `super.tick()`.
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.ai.state.ride_cooldown = mob.ai.state.ride_cooldown.saturating_add(1);
    }
    if server.game_rng().next_int(400) == 0 {
        imitate_nearby_mobs(server, eid);
    }
}

/// `owner.getEyeY() - owner.getY()` for an [`mc_ai::world::OwnerView`]: the view
/// carries the sleeping flag, so a sleeping owner looks from the sleeping pose
/// height (0.2) instead of the standing 1.62.
pub(crate) fn owner_eye_height(owner: &mc_ai::world::OwnerView) -> f64 {
    let pose = if owner.sleeping { beichen_player::pose::SLEEPING } else { beichen_player::pose::STANDING };
    beichen_player::pose_eye_height(pose)
}

#[cfg(test)]
mod owner_eye_tests {
    use super::*;

    fn owner(sleeping: bool) -> mc_ai::world::OwnerView {
        mc_ai::world::OwnerView {
            sleeping,
            sleep_timer: 0,
            block: BlockPos::new(0, 64, 0),
            feet: Vec3::new(0.5, 64.0, 0.5),
            spectator: false,
            flying: false,
            last_hurt_by_mob: None,
            last_hurt_mob: None,
            damage_retaliable: false,
            in_water: false,
            in_powder_snow: false,
            bb: (0.6, 1.8),
        }
    }

    #[test]
    fn sleeping_owner_eye_is_at_bed_height() {
        assert!((owner_eye_height(&owner(true)) - 0.2).abs() < 1e-9);
        assert!((owner_eye_height(&owner(false)) - 1.62).abs() < 1e-9);
    }
}

#[cfg(test)]
mod imitation_tests {
    use super::*;

    /// `Parrot.MOB_SOUND_MAP` (`Parrot`): the map covers 42 types, and **every** one of
    /// them resolves to an entry in the 26.2 `minecraft:sound_event` registry.
    ///
    /// No escape hatch: an unregistered name is not merely wrong, it is unencodable — the holder
    /// codec writes `VarInt 0` for "no registry id", which the client reads as an inline event and
    /// throws on (`failed to decode packet clientbound/minecraft:sound`). The happy ghast is
    /// `SoundEvents.EMPTY` (`Parrot`), which is the registered
    /// `intentionally_empty` (`SoundEvents`) — deliberately silent, not unregistered.
    #[test]
    fn every_imitated_type_maps_to_a_real_sound() {
        assert_eq!(PARROT_IMITATIONS.len(), 41, "the map has 41 entries in 26.4");
        for (mob, sound) in PARROT_IMITATIONS {
            assert!(
                mc_data::registry::protocol_id("minecraft:sound_event", sound).is_some(),
                "{mob} imitates {sound}, which is not a registered sound event"
            );
        }
        // A cave spider and a spider both play the spider sound; happy ghast is no longer in the
        // map in 26.4 so it falls back to ambient.
        assert_eq!(imitated_sound("minecraft:cave_spider"), imitated_sound("minecraft:spider"));
        assert_eq!(imitated_sound("minecraft:happy_ghast"), "minecraft:entity.parrot.ambient");
    }

    /// `getImitatedSound` falls back to the parrot's own ambient for a type outside the map
    /// (`Parrot`) — e.g. a chicken, which a parrot does not imitate.
    #[test]
    fn a_type_outside_the_map_falls_back_to_the_ambient() {
        assert_eq!(imitated_sound("minecraft:chicken"), "minecraft:entity.parrot.ambient");
        assert_eq!(imitated_sound("minecraft:parrot"), "minecraft:entity.parrot.ambient");
    }
}

/// `Wolf.WolfAvoidEntityGoal` (`Wolf`): a llama scares an UNTAMED wolf away when the
/// llama's strength is at least `random.nextInt(5)` — a strength-5 llama always wins, a strength-1
/// llama only 1 time in 5. It wraps `AvoidEntityGoal` (24-block range, 1.5/1.5 speeds) and clears the
/// wolf's target on both `start` and every `tick`, so a fleeing wolf drops its fight.
///
/// The RNG draw in `avoidLlama` happens once per candidate check, which is what `canUse` does, so the
/// goal keeps vanilla's sequence: the draw is made before the base `AvoidEntityGoal` work.
/// `Cat.CatAvoidEntityGoal` predicate: an untamed cat avoids non-crouching players.
/// Creative/spectator players are already excluded by `AvoidEntityGoal`'s default selector.
fn cat_avoid_player(e: &mc_ai::world::EntityRef, mob: &mc_ai::world::PathMob) -> bool {
    !e.discrete && !mob.species.tamable.is_some_and(|t| t.tame)
}

pub struct WolfAvoidLlamaGoal {
    inner: mc_ai::goals::AvoidEntityGoal,
}

impl WolfAvoidLlamaGoal {
    /// `new WolfAvoidEntityGoal<>(this, Llama.class, 24.0F, 1.5, 1.5)` (`Wolf`).
    pub fn new() -> Self {
        Self {
            inner: mc_ai::goals::AvoidEntityGoal::new(
                type_id("minecraft:llama"),
                24.0,
                1.5,
                1.5,
            ),
        }
    }
}

impl Goal for WolfAvoidLlamaGoal {
    /// `WolfAvoidEntityGoal.canUse` (`Wolf`): the base goal would avoid something, the
    /// wolf is untamed, and `llama.getStrength() >= random.nextInt(5)`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        // The wolf must be untamed: `!this.wolf.isTame()`.
        if ctx.mob.species.tamable.is_some_and(|t| t.tame) {
            return false;
        }
        // Find the nearest llama first, then weigh its strength. `avoidLlama` draws exactly once.
        let Some(llama) = nearest_llama(ctx) else { return false };
        let strength = llama.llama_strength.unwrap_or(0);
        if strength < ctx.random.next_int(5) {
            return false;
        }
        // The strength check passed, so the base goal decides from here (it re-finds the same llama).
        self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.can_continue_to_use(ctx)
    }

    /// `WolfAvoidEntityGoal.start` (`Wolf`): drop the target, then the base start.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::ClearTarget);
        self.inner.start(ctx);
    }

    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.stop(ctx);
    }

    /// `WolfAvoidEntityGoal.tick` (`Wolf`): clear the target every tick while fleeing.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::ClearTarget);
        self.inner.tick(ctx);
    }

    fn flags(&self) -> Flags {
        self.inner.flags()
    }

    fn requires_update_every_tick(&self) -> bool {
        self.inner.requires_update_every_tick()
    }
}

/// The nearest llama within `WolfAvoidEntityGoal`'s 24-block box (`AvoidEntityGoal`'s range check),
/// for the untamed wolf's strength roll.
fn nearest_llama(ctx: &GoalCtx<'_>) -> Option<mc_ai::world::EntityRef> {
    let range = 24.0f64;
    ctx.world
        .nearby_entities(ctx.mob.pos, range)
        .into_iter()
        .filter(|e| e.type_name == "minecraft:llama" && e.is_alive)
        .min_by(|a, b| {
            a.distance_to_sqr(ctx.mob.pos)
                .partial_cmp(&b.distance_to_sqr(ctx.mob.pos))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}
