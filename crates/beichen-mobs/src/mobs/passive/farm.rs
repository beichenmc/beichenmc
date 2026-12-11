//! Farm-animal family — `cow`, `mooshroom`, `pig`, `sheep`, `chicken`,
//! `rabbit` (`{cow,pig,sheep,chicken,rabbit}`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` (vanilla `registerGoals`), `mob_interact` (the
//! per-type `mobInteract` overrides) and `custom_server_ai_step` (the
//! chicken egg-lay roll).
//!
//! Documented omissions (goals/behaviour needing systems outside this slice):
//! - Rabbit's inner goals: `RabbitPanicGoal` speed overrides,
//!   `RabbitAvoidEntityGoal` (the EVIL-variant gate), `ClimbOnTopOfPowderSnow`
//!   and `RaidGardenGoal` (crop raiding needs `CarrotBlock` age writes +
//!   `MoveToBlockGoal`); the port registers `PanicGoal`, the player/wolf
//!   avoids (the `Monster.class` avoid has no class-group target kind — see
//!   `mc_ai::goals::TargetKind`) and the shared stroll/look goals.
//! - Rabbit hop control (`RabbitMoveControl`/`RabbitJumpControl`) is
//!   layered over the shared move control in `custom_server_ai_step`
//!   (`rabbit_hop_step`): discrete hops with the landing delay between them.
//! - Pig saddling/riding and the `ItemBasedSteering` boost (`Pig`) are in
//!   `steer.rs` (`try_mount`, `boost`), covered by `rideable_mobs`.
//! - Cow/Pig/Chicken variant + sound-variant *selection* at spawn (biome
//!   temperature classes) — the fields default to the registry defaults
//!   (`Cow` etc.; the same omission as `finalize_spawn`'s cow/pig
//!   draws).
//! - `Sheep.customServerAiStep`'s eat-animation echo is client-only.

use mc_ai::goals::{
    BreedGoal, EatBlockGoal, FloatGoal, FollowParentGoal, HurtByTargetGoal, LookAtPlayerGoal,
    MeleeAttackGoal, NearestAttackableTargetGoal, PanicGoal, RandomLookAroundGoal, TargetKind,
    TemptGoal, WaterAvoidingRandomStrollGoal,
};
use mc_ai::{AiAction, RandomSource};
use mc_data::item::Item;
use mc_data::math::Vec3;

use beichen_player::entity::living::{MobData, MobVariant};
use crate::mobs::interact::{self, InteractionResult};

/// `ItemTags.COW_FOOD` temptation/food predicate (`AbstractCow`).
fn cow_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:cow_food", i.0)
}

/// `ItemTags.PIG_FOOD` (`Pig`).
fn pig_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:pig_food", i.0)
}

/// `ItemTags.SHEEP_FOOD` (`Sheep`).
fn sheep_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:sheep_food", i.0)
}

/// `ItemTags.CHICKEN_FOOD` (`Chicken`).
fn chicken_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:chicken_food", i.0)
}

/// `ItemTags.RABBIT_FOOD` (`Rabbit`).
/// `Rabbit.Variant.EVIL` id (`Rabbit`), the killer bunny.
const RABBIT_EVIL: i32 = 99;
/// `Rabbit.EVIL_ARMOR_VALUE` (`Rabbit`).
const EVIL_ARMOR_VALUE: f64 = 8.0;
/// `Rabbit.EVIL_ATTACK_POWER_INCREMENT` (`Rabbit`) and its `minecraft:evil` modifier id.
const EVIL_ATTACK_POWER_INCREMENT: f64 = 5.0;
const EVIL_ATTACK_POWER_MODIFIER: &str = "minecraft:evil";

fn rabbit_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:rabbit_food", i.0)
}

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `X.registerGoals()` for the family.
pub fn register_goals(name: &str, mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    match name {
        // `AbstractCow.registerGoals` (`AbstractCow`); MushroomCow
        // inherits it unchanged.
        "minecraft:cow" | "minecraft:mooshroom" => {
            goals.add_goal(0, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(PanicGoal::new(2.0)));
            goals.add_goal(2, Box::new(BreedGoal::new(1.0)));
            goals.add_goal(3, Box::new(TemptGoal::new(1.25, cow_food, false)));
            goals.add_goal(4, Box::new(FollowParentGoal::new(1.25)));
            goals.add_goal(
                5,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            goals.add_goal(6, Box::new(LookAtPlayerGoal::new(6.0)));
            goals.add_goal(7, Box::new(RandomLookAroundGoal::new()));
        }
        // `Pig.registerGoals` (`Pig`) — priority 2 unused; the
        // carrot-on-a-stick temptation shares priority 4 with the food one.
        "minecraft:pig" => {
            goals.add_goal(0, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(PanicGoal::new(1.25)));
            goals.add_goal(3, Box::new(BreedGoal::new(1.0)));
            goals.add_goal(
                4,
                Box::new(TemptGoal::new(1.2, |i: Item| i.name() == "minecraft:carrot_on_a_stick", false)),
            );
            goals.add_goal(4, Box::new(TemptGoal::new(1.2, pig_food, false)));
            goals.add_goal(5, Box::new(FollowParentGoal::new(1.1)));
            goals.add_goal(
                6,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            goals.add_goal(7, Box::new(LookAtPlayerGoal::new(6.0)));
            goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
        }
        // `Sheep.registerGoals` (`Sheep`) — the eat-block goal sits
        // at priority 5.
        "minecraft:sheep" => {
            goals.add_goal(0, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(PanicGoal::new(1.25)));
            goals.add_goal(2, Box::new(BreedGoal::new(1.0)));
            goals.add_goal(3, Box::new(TemptGoal::new(1.1, sheep_food, false)));
            goals.add_goal(4, Box::new(FollowParentGoal::new(1.1)));
            goals.add_goal(5, Box::new(EatBlockGoal::new()));
            goals.add_goal(
                6,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            goals.add_goal(7, Box::new(LookAtPlayerGoal::new(6.0)));
            goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
        }
        // `Chicken.registerGoals` (`Chicken`).
        "minecraft:chicken" => {
            goals.add_goal(0, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(PanicGoal::new(1.4)));
            goals.add_goal(2, Box::new(BreedGoal::new(1.0)));
            goals.add_goal(3, Box::new(TemptGoal::new(1.0, chicken_food, false)));
            goals.add_goal(4, Box::new(FollowParentGoal::new(1.1)));
            goals.add_goal(
                5,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            goals.add_goal(6, Box::new(LookAtPlayerGoal::new(6.0)));
            goals.add_goal(7, Box::new(RandomLookAroundGoal::new()));
        }
        // `Rabbit.registerGoals` (`Rabbit`) — the subset whose
        // goal classes exist in `mc-ai` (see the module docs). The player and
        // wolf avoids keep the vanilla distances/speeds.
        "minecraft:rabbit" => {
            // `Rabbit.setVariant(EVIL)` (`Rabbit`) runs when the variant is applied;
            // the port applies it while registering the goal set (entity load registers after
            // the NBT read). The killer bunny never avoids (`RabbitAvoidEntityGoal.canUse`,
            // `Rabbit`).
            let evil = matches!(mob.variant, MobVariant::Rabbit { variant: RABBIT_EVIL, .. });
            goals.add_goal(1, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(PanicGoal::new(2.2)));
            goals.add_goal(2, Box::new(BreedGoal::new(0.8)));
            goals.add_goal(3, Box::new(TemptGoal::new(1.0, rabbit_food, false)));
            if !evil {
                goals.add_goal(
                    4,
                    Box::new(mc_ai::goals::AvoidEntityGoal::new(
                        type_id("minecraft:player"),
                        8.0,
                        2.2,
                        2.2,
                    )),
                );
                goals.add_goal(
                    4,
                    Box::new(mc_ai::goals::AvoidEntityGoal::new(
                        type_id("minecraft:wolf"),
                        10.0,
                        2.2,
                        2.2,
                    )),
                );
            }
            goals.add_goal(
                6,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.6, 0.001)),
            );
            goals.add_goal(11, Box::new(LookAtPlayerGoal::new(10.0)));
            if evil {
                // `Rabbit.setVariant(EVIL)` (`Rabbit`): armor 8, the melee attack,
                // the alerting hurt-by target, the player and wolf hunts, and +5 attack damage.
                mob.living
                    .attributes
                    .ensure(&mc_rules::attributes::ARMOR)
                    .set_base_value(EVIL_ARMOR_VALUE);
                mob.living.attributes.ensure(&mc_rules::attributes::ATTACK_DAMAGE).add_or_update_transient_modifier(
                    mc_rules::attributes::AttributeModifier {
                        id: EVIL_ATTACK_POWER_MODIFIER.into(),
                        amount: EVIL_ATTACK_POWER_INCREMENT,
                        operation: mc_rules::attributes::ModifierOp::AddValue,
                    },
                );
                goals.add_goal(4, Box::new(MeleeAttackGoal::new(1.4, true)));
                mob.ai.targets.add_goal(
                    1,
                    Box::new(HurtByTargetGoal::new(Vec::new()).set_alert_others(None)),
                );
                mob.ai.targets.add_goal(
                    2,
                    Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
                );
                mob.ai.targets.add_goal(
                    2,
                    Box::new(NearestAttackableTargetGoal::new(TargetKind::TypeId(type_id("minecraft:wolf")), true)),
                );
            }
        }
        _ => {}
    }
}

/// The `customServerAiStep` extras for the family.
///
/// Vanilla anchors: `Chicken.aiStep`'s egg lay (`Chicken`);
/// `Sheep.customServerAiStep` (`Sheep`) only mirrors the goal's
/// eat-animation counter for the client, so it is not modelled.
pub fn custom_server_ai_step(
    mob: &mut MobData,
    actions: &mut Vec<AiAction>,
    _game_time: i64,
    rng: &mut impl RandomSource,
    _difficulty_effective: f32,
) {
    if matches!(mob.variant, MobVariant::Rabbit { .. }) {
        rabbit_hop_step(mob, actions, rng);
        return;
    }
    let MobVariant::Chicken { egg_time, jockey, .. } = &mut mob.variant else {
        return;
    };
    if mob.living.dead || mob.living.health <= 0.0 || mob.age < 0 || *jockey {
        return;
    }
    *egg_time -= 1;
    if *egg_time <= 0 {
        actions.push(AiAction::LayEgg);
        *egg_time = rng.next_int(6000) + 6000;
    }
}

/// `Rabbit.jumpDelayTicks` after landing (`Rabbit.setLandingDelay`): 10 ticks
/// unless the move speed modifier is at least the panic 2.2, then 1.
const RABBIT_LANDING_DELAY: i32 = 10;
const RABBIT_PANIC_LANDING_DELAY: i32 = 1;
/// `Rabbit.startJumping`: `jumpDuration = 10`.
const RABBIT_JUMP_DURATION: i32 = 10;
/// `Rabbit.setLandingDelay`'s panic threshold on the move speed modifier.
const RABBIT_PANIC_SPEED: f64 = 2.2;

/// The rabbit hop state (`Rabbit.jumpTicks`/`jumpDuration`/`jumpDelayTicks`/
/// `wasOnGround`). It is transient AI state vanilla never saves, so it rides
/// the cube-mob hop slots of the AI body, which rabbits never use (only the
/// slime goals write them): `slime_jump_delay` packs the jump delay (low 16
/// bits) and the remaining hop ticks (high bits); `slime_aggressive` is
/// `wasOnGround`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RabbitHop {
    jump_delay: i32,
    hop_ticks: i32,
    was_on_ground: bool,
}

impl RabbitHop {
    fn load(state: &mc_ai::PathMob) -> Self {
        let packed = state.slime_jump_delay;
        Self {
            jump_delay: packed & 0xFFFF,
            hop_ticks: (packed >> 16) & 0xFF,
            was_on_ground: state.slime_aggressive,
        }
    }

    fn store(self, state: &mut mc_ai::PathMob) {
        state.slime_jump_delay = (self.jump_delay.clamp(0, 0xFFFF)) | (self.hop_ticks.clamp(0, 0xFF) << 16);
        state.slime_aggressive = self.was_on_ground;
    }
}

/// What one rabbit hop step decided (pure, for the unit tests).
#[derive(Clone, Copy, Debug, PartialEq)]
struct HopDecision {
    /// Keep the move control's horizontal drive this tick; false zeroes it
    /// (`RabbitMoveControl.tick`: `setSpeedModifier(0.0)` on the ground between hops).
    drive: bool,
    /// `LivingEntity.jumping` for the travel step.
    jumping: bool,
    /// A hop started this tick (`Rabbit.startJumping`: jump sound + entity event 1).
    started: bool,
    /// `Rabbit.getJumpPower`'s vertical factor (`0.3`, `0.2` at a stroll, `0.5` to climb).
    jump_power: f32,
}

/// `Rabbit.customServerAiStep` + `RabbitMoveControl.tick` + `Rabbit.aiStep`'s
/// jump-tick countdown over the move control's output. `wants_move` is a set
/// wanted position with a positive speed (`moveControl.hasWanted()`),
/// `speed_modifier` its modifier, `wants_jump` the jump control's own request
/// (an obstacle step or the float goal, `RabbitJumpControl.wantJump`).
fn rabbit_hop_decide(
    hop: &mut RabbitHop,
    on_ground: bool,
    wants_move: bool,
    wants_jump: bool,
    speed_modifier: f64,
    horizontal_collision: bool,
) -> HopDecision {
    if hop.jump_delay > 0 {
        hop.jump_delay -= 1;
    }
    let mut started = false;
    if on_ground {
        if !hop.was_on_ground {
            // Landing: `setJumping(false)` + `checkLandingDelay()`.
            hop.hop_ticks = 0;
            hop.jump_delay =
                if speed_modifier < RABBIT_PANIC_SPEED { RABBIT_LANDING_DELAY } else { RABBIT_PANIC_LANDING_DELAY };
        }
        if hop.hop_ticks == 0 && (wants_jump || (wants_move && hop.jump_delay == 0)) {
            // `startJumping()`: the jump control's request hops at once, a plain
            // move waits out the landing delay.
            hop.hop_ticks = RABBIT_JUMP_DURATION;
            started = true;
        }
    }
    let hopping = hop.hop_ticks > 0;
    // `RabbitMoveControl.tick`: on the ground and not jumping, the speed modifier is 0.
    let drive = !on_ground || hopping || wants_jump;
    let mut jump_power = if speed_modifier <= 0.6 { 0.2 } else { 0.3 };
    if horizontal_collision || wants_jump {
        jump_power = 0.5;
    }
    // `Rabbit.aiStep`: `jumpTicks` runs up to `jumpDuration`, then `setJumping(false)`.
    if hop.hop_ticks > 0 {
        hop.hop_ticks -= 1;
    }
    hop.was_on_ground = on_ground;
    HopDecision { drive, jumping: hopping && on_ground, started, jump_power }
}

/// Applies [`rabbit_hop_decide`] to the live AI body: rabbits move in discrete hops
/// with a pause between them instead of sliding along the ground at full speed.
fn rabbit_hop_step(mob: &mut MobData, actions: &mut Vec<AiAction>, rng: &mut impl RandomSource) {
    if mob.living.dead || mob.ai.state.no_ai || mob.ai.state.is_passenger {
        return;
    }
    let state = &mut mob.ai.state;
    let mut hop = RabbitHop::load(state);
    let wants_move = state.speed.abs() > 1.0e-6 && (state.zza.abs() > 1.0e-6 || state.xxa.abs() > 1.0e-6);
    let speed_modifier =
        if state.movement_speed > 0.0 { f64::from(state.speed) / state.movement_speed } else { 0.0 };
    let decision = rabbit_hop_decide(
        &mut hop,
        state.on_ground,
        wants_move,
        state.jumping,
        speed_modifier,
        state.horizontal_collision,
    );
    hop.store(state);
    if !decision.drive {
        state.speed = 0.0;
        state.zza = 0.0;
        state.xxa = 0.0;
    }
    state.jumping = decision.jumping;
    if decision.started {
        // `Rabbit.setJumping(true)`: the jump sound at `((r - r) * 0.2 + 1) * 0.8`;
        // `jumpFromGround` broadcasts entity event 1 (the client's hop animation).
        let pitch = ((rng.next_float() - rng.next_float()) * 0.2 + 1.0) * 0.8;
        actions.push(AiAction::MobSound { name: "minecraft:entity.rabbit.jump", volume: 1.0, pitch });
        actions.push(AiAction::EntityEvent(1));
    }
    // `getJumpPower(f / 0.42F)` = `JUMP_STRENGTH * f / 0.42`: carried as a transient
    // (never saved) `add_multiplied_total` modifier of `f / 0.42 - 1`, rewritten only
    // when the factor changes (stroll 0.2 / hop 0.3 / climb 0.5).
    let amount = f64::from(decision.jump_power) / 0.42 - 1.0;
    let current = mob
        .living
        .attributes
        .get("jump_strength")
        .and_then(|a| a.get_modifier(RABBIT_JUMP_POWER_MODIFIER))
        .map(|m| m.amount);
    if current.is_none_or(|c| (c - amount).abs() > 1.0e-6) {
        mob.living.attributes.ensure(&mc_rules::attributes::JUMP_STRENGTH).add_or_update_transient_modifier(
            mc_rules::attributes::AttributeModifier {
                id: RABBIT_JUMP_POWER_MODIFIER.into(),
                amount,
                operation: mc_rules::attributes::ModifierOp::AddMultipliedTotal,
            },
        );
    }
}

/// The transient jump-strength modifier id carrying `Rabbit.getJumpPower`'s factor.
const RABBIT_JUMP_POWER_MODIFIER: &str = "beichenmc:rabbit_jump_power";

/// `Chicken.dropFromGiftLootTable(CHICKEN_LAY)` (`Chicken`) —
/// the egg item by the chicken's variant (`gameplay/chicken_lay`: temperate →
/// egg, warm → brown egg, cold → blue egg).
pub fn lay_egg(server: &mut beichen_state::ServerState, eid: i32) {
    let variant = match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Chicken { variant, .. }) => variant.clone(),
        _ => return,
    };
    let item_name = match variant.as_deref() {
        Some("minecraft:warm") => "minecraft:brown_egg",
        Some("minecraft:cold") => "minecraft:blue_egg",
        _ => "minecraft:egg",
    };
    let Some(item) = Item::from_name(item_name) else { return };
    // `dropFromGiftLootTable(level, CHICKEN_LAY, this::spawnAtLocation)` (`Chicken`):
    // the egg is `spawnAtLocation` at the chicken's FEET, in its level, no scatter.
    let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) else { return };
    let level = server.entity_level(eid);
    crate::entities::spawn_at_location_offset(
        server,
        eid,
        level,
        feet,
        0.0,
        mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() },
    );
    // `this.playSound(SoundEvents.CHICKEN_EGG, 1.0F, (random.nextFloat() -
    // random.nextFloat()) * 0.2F + 1.0F)` (`Chicken`) — the
    // chicken's own `Entity.random` stream.
    let pitch = server
        .entity_random(eid)
        .map(|rng| (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0)
        .unwrap_or(1.0);
    interact::play_mob_sound(server, eid, "minecraft:entity.chicken.egg", 1.0, pitch);
}

/// `X.mobInteract(player, hand)` + the inherited `Animal`/`AgeableMob` flow.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    let Some(name) = interact::mob_name(server, eid) else {
        return InteractionResult::Pass;
    };
    match name {
        // `AbstractCow.mobInteract` (`AbstractCow`): bucket →
        // milk, else the feed flow.
        "minecraft:cow" => {
            if interact::try_milk(server, player_id, eid, hand, "minecraft:milk_bucket", "minecraft:entity.cow.milk")
            {
                return InteractionResult::Success;
            }
            animal_interact(server, player_id, eid, hand, "minecraft:cow_food", None)
        }
        // `MushroomCow.mobInteract` (`MushroomCow`), in vanilla's
        // order: bowl → (suspicious) stew, shears → mushroom shear, a brown
        // adult fed an effect holder → stored stew effects, then the
        // AbstractCow flow (bucket milk, feed).
        "minecraft:mooshroom" => {
            if mooshroom_bowl(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            if interrupt_mooshroom_shear(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            if let Some(result) = mooshroom_feed_effect_holder(server, player_id, eid, hand) {
                return result;
            }
            if interact::try_milk(server, player_id, eid, hand, "minecraft:milk_bucket", "minecraft:entity.cow.milk")
            {
                return InteractionResult::Success;
            }
            animal_interact(server, player_id, eid, hand, "minecraft:cow_food", None)
        }
        // `Pig.mobInteract` (`Pig`): food → feed; a saddled pig rides (below); else a held
        // saddle equips into the SADDLE slot.
        "minecraft:pig" => {
            let food = interact::held_is_in_tag(server, player_id, hand, "minecraft:pig_food");
            // `Pig.mobInteract`'s ride branch (`Pig`):
            // `!isFood(held) && isSaddled() && !isVehicle()
            // && !isSecondaryUseActive()` → `startRiding`.
            if let Some(result) =
                crate::mobs::steer::try_mount(server, player_id, eid, food)
            {
                return result;
            }
            if food {
                return animal_interact(server, player_id, eid, hand, "minecraft:pig_food", Some("minecraft:entity.pig.eat"));
            }
            if equip_saddle(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            InteractionResult::Pass
        }
        // `Sheep.mobInteract` (`Sheep`): shears → shear, else the
        // feed flow.
        "minecraft:sheep" => {
            if interact::try_shear_sheep(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            animal_interact(server, player_id, eid, hand, "minecraft:sheep_food", None)
        }
        "minecraft:chicken" => {
            animal_interact(server, player_id, eid, hand, "minecraft:chicken_food", None)
        }
        "minecraft:rabbit" => {
            animal_interact(server, player_id, eid, hand, "minecraft:rabbit_food", None)
        }
        // `Hoglin.mobInteract` (`Hoglin`) → `Animal.mobInteract`: the hoglin food tag (crimson fungus)
        // feeds an adult into love or ages a baby up.
        "minecraft:hoglin" => animal_interact(server, player_id, eid, hand, "minecraft:hoglin_food", None),
        _ => InteractionResult::Pass,
    }
}

/// `Animal.mobInteract` (`Animal`) then `AgeableMob.mobInteract`'s
/// golden dandelion (`AgeableMob`).
fn animal_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
    food_tag: &str,
    eat_sound: Option<&'static str>,
) -> InteractionResult {
    if interact::held_is_in_tag(server, player_id, hand, food_tag) {
        if let Some(result) = interact::feed_animal(server, player_id, eid, hand, eat_sound) {
            return result;
        }
    }
    if interact::try_golden_dandelion(server, player_id, eid, hand) {
        return InteractionResult::Success;
    }
    InteractionResult::Pass
}

/// `Pig.mobInteract`'s saddle-equip tail: an adult, alive pig takes a saddle
/// into the SADDLE slot (`canUseSlot(SADDLE)`, `Pig`).
fn equip_saddle(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = interact::held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:saddle" {
        return false;
    }
    let (adult, alive, already) = match interact::mob_ref(server, eid) {
        Some(m) => (
            m.age >= 0,
            !m.living.dead && m.living.health > 0.0,
            !m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty(),
        ),
        None => return false,
    };
    if !adult || !alive || already {
        return false;
    }
    let Some(mob) = interact::mob_mut(server, eid) else { return false };
    interact::equip_slot_one(mob, beichen_player::entity::living::SLOT_SADDLE, stack);
    crate::mobs::broadcast_mob_equipment(server, eid);
    interact::use_player_item(server, player_id, hand);
    interact::play_mob_sound_default(server, eid, "minecraft:entity.pig.saddle");
    true
}

/// `MushroomCow.mobInteract`'s bowl branch (`MushroomCow`): an
/// adult turns a bowl into suspicious stew (consuming the stored
/// `stewEffects`) or mushroom stew, via `createFilledResult(…, false)`, and
/// plays the (suspicious) milk sound.
fn mooshroom_bowl(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    if interact::held_stack(server, player_id, hand).item.name() != "minecraft:bowl" {
        return false;
    }
    let stew_effects = match interact::mob_mut(server, eid) {
        Some(m) if m.age >= 0 => match &mut m.variant {
            MobVariant::Mooshroom { stew_effects, .. } => stew_effects.take(),
            _ => return false,
        },
        _ => return false,
    };
    let suspicious = stew_effects.is_some();
    let stew_name = if suspicious { "minecraft:suspicious_stew" } else { "minecraft:mushroom_stew" };
    let Some(item) = mc_data::item::Item::from_name(stew_name) else { return false };
    let mut stew = mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() };
    if let Some(component) = stew_effects
        .as_deref()
        .and_then(beichen_menu::recipes::suspicious_stew_component)
    {
        stew.patch.set(mc_data::components::SUSPICIOUS_STEW_EFFECTS, component);
    }
    beichen_gameplay_world::cauldron::create_filled_result_with(server, player_id, hand, stew, false);
    let sound = if suspicious { "minecraft:entity.mooshroom.suspicious_milk" } else { "minecraft:entity.mooshroom.milk" };
    interact::play_mob_sound_default(server, eid, sound);
    true
}

/// `MushroomCow.mobInteract`'s brown branch (`MushroomCow`): a
/// brown adult offered a `SuspiciousEffectHolder` (`getEffectsFromItemStack`,
/// ) eats it and stores its effects — unless it already holds
/// some (smoke particles, client-side only). `None` = not an effect holder
/// (fall through to `super.mobInteract`).
fn mooshroom_feed_effect_holder(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
) -> Option<InteractionResult> {
    let (brown_adult, already_fed) = match interact::mob_ref(server, eid) {
        Some(m) => match &m.variant {
            MobVariant::Mooshroom { variant, stew_effects, .. } => (*variant == 1 && m.age >= 0, stew_effects.is_some()),
            _ => return None,
        },
        None => return None,
    };
    if !brown_adult {
        return None;
    }
    let held = interact::held_stack(server, player_id, hand);
    let effects = beichen_menu::recipes::suspicious_effects(held.item.name())?;
    // `MushroomCow.mobInteract`'s brown-cow arm (`MushroomCow`,
    // 26.3): an already-fed cow emits `SMOKE` at the cow, a
    // freshly fed one consumes the flower and emits `EFFECT`.
    // Both are `ServerLevel.sendParticles(..., count, 0.5, 0.0, 0.5, 0.0,
    // 0.2, 0.0, ALTERNATIVE_WITH_SPEED)`: 26.3 moved the loop of
    // `level.addParticle` calls onto one server packet.
    if already_fed {
        if let Some(pos) = interact::mob_center(server, eid) {
            let level = server.entity_level(eid);
            // `getY(0.5)` = feet + bbHeight * 0.5 (`Entity`), so 0.7
            // above the feet on the 1.4-tall adult cow (`EntityTypes`).
            let (_, h) = interact::entity_dims(server, eid);
            let y = pos.y + h as f64 * 0.5;
            beichen_combat::fishing::send_particle_options_alternative_with_speed(
                server,
                level,
                mc_protocol::metadata::ParticleOptions::named(
                    "minecraft:smoke",
                    mc_protocol::metadata::ParticleData::None,
                ),
                Vec3::new(pos.x, y, pos.z),
                2,
                Vec3::new(0.5, 0.0, 0.5),
                Vec3::new(0.0, 0.2, 0.0),
            );
        }
    } else {
        // `itemStack.consume(1, player)` — a creative no-op.
        interact::use_player_item(server, player_id, hand);
        if let Some(m) = interact::mob_mut(server, eid) {
            if let MobVariant::Mooshroom { stew_effects, .. } = &mut m.variant {
                *stew_effects = Some(effects.to_vec());
            }
        }
        // `SpellParticleOption.create(EFFECT, -1, 1.0F)`.
        if let Some(pos) = interact::mob_center(server, eid) {
            let level = server.entity_level(eid);
            let (_, h) = interact::entity_dims(server, eid);
            let y = pos.y + h as f64 * 0.5;
            beichen_combat::fishing::send_particle_options_alternative_with_speed(
                server,
                level,
                mc_protocol::metadata::ParticleOptions::named(
                    "minecraft:effect",
                    mc_protocol::metadata::ParticleData::Spell { color: -1, power: 1.0 },
                ),
                Vec3::new(pos.x, y, pos.z),
                4,
                Vec3::new(0.5, 0.0, 0.5),
                Vec3::new(0.0, 0.2, 0.0),
            );
        }
    }
    Some(InteractionResult::Success)
}

/// `MushroomCow` shearing (`MushroomCow`): drop the
/// mushroom loot, then convert to a plain cow.
fn interrupt_mooshroom_shear(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = interact::held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:shears" {
        return false;
    }
    shear_mooshroom(server, eid, Some((player_id, hand)), &stack)
}

/// `MushroomCow.shear` (`MushroomCow`) and `readyForShearing` = `!isBaby()`: the mushroom
/// loot, the player's `usePlayerItem` for a player (`user`), then the conversion to a cow. A dispenser passes no user.
pub fn shear_mooshroom(server: &mut beichen_state::ServerState, eid: i32, user: Option<(i32, u8)>, tool: &mc_protocol::item::ItemStack) -> bool {
    let (variant, ready) = match interact::mob_ref(server, eid) {
        Some(m) => match m.variant {
            MobVariant::Mooshroom { variant, .. } => (
                variant,
                !m.living.dead && m.living.health > 0.0 && m.age >= 0,
            ),
            _ => return false,
        },
        None => return false,
    };
    if !ready {
        return false;
    }
    interact::play_mob_sound_default(server, eid, "minecraft:entity.mooshroom.shear");
    // `dropFromShearingLootTable(level, SHEAR_MOOSHROOM, tool, …)` (`MushroomCow`): the `mooshroom/variant`
    // dispatch of `shearing/mooshroom.json`, five rolls of one mushroom (`mooshroom/red.json`, `brown.json`).
    let variant_name = if variant == 1 { "brown" } else { "red" };
    let components = |name: &str| -> Option<serde_json::Value> {
        (name == "minecraft:mooshroom/variant").then(|| serde_json::Value::String(variant_name.to_string()))
    };
    let info = mc_loot::EntityInfo {
        type_name: Some("minecraft:mooshroom"),
        is_living: true,
        components: Some(&components),
        ..Default::default()
    };
    let drops = interact::shearing_drops(server, eid, "minecraft:shearing/mooshroom", &info, tool);
    if let Some(feet) = interact::feet_pos(server, eid) {
        let level = server.entity_level(eid);
        let height = interact::mob_ref(server, eid).map(|m| m.dims().1 as f64).unwrap_or(0.0);
        let at = Vec3::new(feet.x, feet.y + height, feet.z);
        // `MushroomCow.shear` → `new ItemEntity(level, getX(), getY(1.0), getZ(), drop.copyWithCount(1))` for each count
        // (`MushroomCow`): the feet plus the bounding-box height, a bare constructor (pickup delay 0).
        for drop in drops {
            for _ in 0..drop.count {
                crate::entities::spawn_item_ctor(
                    server,
                    level,
                    at,
                    0,
                    mc_protocol::item::ItemStack { item: drop.item, count: 1, patch: drop.patch.clone() },
                );
            }
        }
    }
    if let Some((player_id, hand)) = user {
        beichen_gameplay_world::items::hurt_hand(server, player_id, hand, 1);
    }
    // `convertTo(EntityType.COW, ConversionParams.single(this, false, false), ..)` (`MushroomCow`): the body
    // is replaced in place, so the custom name, leash, tags, passengers and the rest of `convertCommon` carry over.
    crate::mobs::convert_mob(server, eid, "minecraft:cow", false, false, 0);
    true
}

/// `X.getBreedOffspring` type for the family (`EntityType.<X>` per type).
pub fn offspring_type(name: &str) -> Option<&'static str> {
    match name {
        "minecraft:cow" => Some("minecraft:cow"),
        "minecraft:mooshroom" => Some("minecraft:mooshroom"),
        "minecraft:pig" => Some("minecraft:pig"),
        "minecraft:sheep" => Some("minecraft:sheep"),
        "minecraft:chicken" => Some("minecraft:chicken"),
        "minecraft:rabbit" => Some("minecraft:rabbit"),
        "minecraft:hoglin" => Some("minecraft:hoglin"),
        _ => None,
    }
}

#[cfg(test)]
mod rabbit_hop_tests {
    use super::*;

    /// Simulates `ticks` of a rabbit that always wants to move, with a hop lasting
    /// `air_ticks` in the air; returns the ticks on which horizontal drive was on
    /// while standing on the ground.
    fn ground_drive_ticks(speed_modifier: f64, ticks: i32, air_ticks: i32) -> (Vec<i32>, i32) {
        let mut hop = RabbitHop { jump_delay: 0, hop_ticks: 0, was_on_ground: true };
        let mut airborne_left = 0;
        let mut ground_drive = Vec::new();
        let mut hops = 0;
        for t in 0..ticks {
            let on_ground = airborne_left == 0;
            let d = rabbit_hop_decide(&mut hop, on_ground, true, false, speed_modifier, false);
            if on_ground && d.drive {
                ground_drive.push(t);
            }
            if airborne_left > 0 {
                airborne_left -= 1;
            } else if d.jumping {
                hops += 1;
                airborne_left = air_ticks;
            }
        }
        (ground_drive, hops)
    }

    #[test]
    fn strolling_rabbit_pauses_ten_ticks_between_hops() {
        let (drive, hops) = ground_drive_ticks(0.6, 200, 8);
        // One ground tick of drive per hop (the take-off), never a continuous slide.
        assert_eq!(drive.len() as i32, hops);
        for w in drive.windows(2) {
            assert!(w[1] - w[0] >= 8 + 10, "hop at {} then {}: no landing pause", w[0], w[1]);
        }
        assert!(hops >= 8 && hops <= 12, "{hops} hops in 10 s");
    }

    #[test]
    fn panicking_rabbit_hops_back_to_back_but_never_slides() {
        let (drive, hops) = ground_drive_ticks(2.2, 200, 8);
        assert_eq!(drive.len() as i32, hops);
        for w in drive.windows(2) {
            assert!(w[1] - w[0] >= 8 + 1);
        }
    }

    #[test]
    fn idle_rabbit_stands_still() {
        let mut hop = RabbitHop { jump_delay: 0, hop_ticks: 0, was_on_ground: true };
        for _ in 0..40 {
            let d = rabbit_hop_decide(&mut hop, true, false, false, 0.0, false);
            assert!(!d.drive && !d.jumping && !d.started);
        }
    }

    #[test]
    fn jump_power_tracks_speed_and_obstacles() {
        let mut hop = RabbitHop { jump_delay: 0, hop_ticks: 0, was_on_ground: true };
        assert_eq!(rabbit_hop_decide(&mut hop, true, true, false, 0.6, false).jump_power, 0.2);
        let mut hop = RabbitHop { jump_delay: 0, hop_ticks: 0, was_on_ground: true };
        assert_eq!(rabbit_hop_decide(&mut hop, true, true, false, 2.2, false).jump_power, 0.3);
        let mut hop = RabbitHop { jump_delay: 5, hop_ticks: 0, was_on_ground: true };
        let d = rabbit_hop_decide(&mut hop, true, true, true, 1.0, false);
        assert_eq!(d.jump_power, 0.5);
        assert!(d.started, "the jump control's own request hops through the delay");
    }

    #[test]
    fn hop_state_round_trips_through_the_ai_body() {
        let mut state = mc_ai::PathMob::default();
        let hop = RabbitHop { jump_delay: 10, hop_ticks: 7, was_on_ground: true };
        hop.store(&mut state);
        assert_eq!(RabbitHop::load(&state), hop);
    }
}
