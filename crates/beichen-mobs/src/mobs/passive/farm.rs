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
//! - Rabbit hop control (`RabbitMoveControl`/`RabbitJumpControl`,
//!   `jumpFromGround` entity event 1) — the port uses the shared ground
//!   navigation.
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
