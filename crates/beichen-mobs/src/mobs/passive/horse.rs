//! Equine rideable family — `horse`, `donkey`, `mule`,
//! `skeleton_horse`, `zombie_horse`, `llama`,
//! `trader_llama`, `camel`
//! (`equine` +
//! `.../animal/camel`).
//!
//! This file holds the vanilla per-type hooks:
//!
//! - [`register_goals`] — `AbstractHorse.registerGoals`
//!   (`AbstractHorse`) + `addBehaviourGoals`
//!   (`Float` 0, `MountPanic` 1.2, `Tempt` 1.25);
//! - [`mob_interact`] — `AbstractHorse.mobInteract`
//!   (`AbstractHorse`) + `Horse.mobInteract`
//!   (`Horse`) + `AbstractChestedHorse`
//!   untamed `makeMad`/chest/body arms
//!   (`AbstractChestedHorse`, inherited by
//!   `Llama`/`TraderLlama`, which override no `mobInteract`);
//! - [`taming_step`] — the `RunAroundLikeCrazy` roll
//!   (`RunAroundLikeCrazyGoal`), run from
//!   `custom_server_ai_step` (the goal runtime cannot read
//!   the variant's tame flag through `PathMob`, so the whole
//!   roll — `canUse`/`tick` — runs against the live
//!   `MobData` here; the goal is therefore not registered);
//! - [`travel_rodden`] — the `travelRidden` server half
//!   (`LivingEntity`,
//!   `AbstractHorse`): the rider is a live
//!   client, so the port mirrors vanilla's
//!   `isLocalInstanceAuthoritative() == false` branch —
//!   rotation + jump bookkeeping only, velocity zeroed, and
//!   the motion itself arrives client-authoritative via
//!   `ServerboundMoveVehicle` (`handle_move_vehicle`);
//! - [`on_player_jump`]/[`handle_start_jump`]/[`handle_stop_jump`]
//!   — `AbstractHorse`'s `PlayerRideableJumping` impl
//!   (`AbstractHorse`,
//!   `PlayerRideableJumping`).
//!
//! Divergences: `Horse.randomizeAttributes` (the spawn-time
//! health/speed/jump randomization, `Horse`) is
//! elided — the port keeps the deterministic
//! `createBaseHorseAttributes` base values (the tests summon
//! with explicit NBT anyway). `Camel.dashCooldown` is plain
//! tick state on the variant.

use mc_ai::goals::{HurtByTargetGoal, NearestAttackableTargetGoal, TargetKind};
use mc_ai::goals::{
    BreedGoal, FloatGoal, FollowParentGoal, LookAtPlayerGoal,
    RandomLookAroundGoal, TemptGoal, WaterAvoidingRandomStrollGoal,
};
use mc_data::item::Item;
use mc_data::math::Vec3;
use uuid::Uuid;

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY, SLOT_SADDLE};
use beichen_player::entity::store::EntData;
use crate::mobs::interact::{self, InteractionResult};
use beichen_gameplay_world::passengers;
use beichen_state::misc_state::SoundSource;

/// The equine family's entity-type ids — the runtime stand-in for vanilla's
/// `AbstractHorse.class`, which `AbstractHorse.registerGoals` passes to
/// `BreedGoal` (`AbstractHorse`) and `Llama.registerGoals` to its own
/// (`Llama`). Resolved once; unknown names are skipped.
fn equine_family_ids() -> Vec<u16> {
    [
        "minecraft:horse",
        "minecraft:donkey",
        "minecraft:mule",
        "minecraft:skeleton_horse",
        "minecraft:zombie_horse",
        "minecraft:llama",
        "minecraft:trader_llama",
        "minecraft:camel",
    ]
    .iter()
    .filter_map(|n| mc_data::registry::protocol_id("minecraft:entity_type", n))
    .map(|id| id as u16)
    .collect()
}

/// `ItemTags.HORSE_TEMPT_ITEMS` (`AbstractHorse`).
fn horse_tempt_item(i: Item) -> bool {
    i.0 != 0 && mc_data::tags::item_contains("minecraft:horse_tempt_items", i.0)
}

/// `ItemTags.LLAMA_TEMPT_ITEMS` (`Llama`).
fn llama_tempt_item(i: Item) -> bool {
    i.0 != 0 && mc_data::tags::item_contains("minecraft:llama_tempt_items", i.0)
}

/// `ItemTags.HORSE_FOOD` (`AbstractHorse`).
fn horse_food(i: Item) -> bool {
    i.0 != 0 && mc_data::tags::item_contains("minecraft:horse_food", i.0)
}

/// `ItemTags.LLAMA_FOOD` (`Llama`).
fn llama_food(i: Item) -> bool {
    i.0 != 0 && mc_data::tags::item_contains("minecraft:llama_food", i.0)
}

/// `AbstractHorse.registerGoals` (`AbstractHorse`)
/// + `addBehaviourGoals` for the equine family, and
/// `Llama.registerGoals` (`Llama`) for the llama
/// pair.
///
/// Divergences: `MountPanicGoal` is the port's plain
/// `PanicGoal` (the mounted-panic distinction is not observable
/// without a panic-state snapshot); `RandomStandGoal` (9) is
/// not modelled; the llama's `LlamaFollowCaravanGoal` (2) is ported
/// (`RangedAttackGoal` (3) is — see [`spit_at`]). The vanilla `Camel`
/// has an empty `registerGoals` (`Camel`) and runs
/// the `CamelAi` brain instead — the port has no camel brain, so
/// the abstract-horse goal set stands in for its wandering.
pub fn register_goals(name: &str, mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let llama = name == "minecraft:llama" || name == "minecraft:trader_llama";
    // `RunAroundLikeCrazyGoal` (priority 1) is NOT registered here:
    // the goal runtime cannot read the variant's tame/temper state
    // through `PathMob`, so the whole roll runs in [`taming_step`]
    // from `custom_server_ai_step` (the vanilla goal's
    // `canUse`/`tick` bodies are ported there verbatim).
    if llama {
        // `Llama.registerGoals` (`Llama`) — its own
        // set (no `AbstractHorse` super call): `Float` 0,
        // `RunAroundLikeCrazy` 1.2 @1, `FollowCaravan` @2,
        // `RangedAttack`/`Panic` 1.2 @3, `Breed` 4, `Tempt`
        // (llama items) 5, `FollowParent` 6, `Stroll` 0.7 @7,
        // `LookAtPlayer` 8, `RandomLookAround` 9.
        goals.add_goal(0, Box::new(FloatGoal::new()));
        // `LlamaFollowCaravanGoal(this, 2.0999999046325684)` (`Llama`).
        goals.add_goal(2, Box::new(mc_ai::goals::LlamaFollowCaravanGoal::new(2.0999999046325684)));
        // `RangedAttackGoal(this, 1.25, 40, 20.0F)` (`Llama`) — the
        // spit; the panic goal sits at the same priority right after it
        // matching vanilla's registration order.
        goals.add_goal(
            3,
            Box::new(mc_ai::goals::RangedAttackGoal::new(
                mc_ai::goals::RangedKind::LlamaSpit,
                1.25,
                40,
                20.0,
            )),
        );
        goals.add_goal(3, Box::new(mc_ai::goals::PanicGoal::new(1.2)));
        goals.add_goal(4, Box::new(BreedGoal::for_family(equine_family_ids(), 1.0)));
        goals.add_goal(5, Box::new(TemptGoal::new(1.25, llama_tempt_item, false)));
        goals.add_goal(6, Box::new(FollowParentGoal::new(1.0)));
        goals.add_goal(
            7,
            Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.7, 0.001)),
        );
        goals.add_goal(8, Box::new(LookAtPlayerGoal::new(6.0)));
        goals.add_goal(9, Box::new(RandomLookAroundGoal::new()));
        // `Llama.registerGoals`'s target selector (`Llama`):
        // `LlamaHurtByTargetGoal` @1 (plain `HurtByTargetGoal` + the
        // `didSpit` stop, applied by [`pre_tick`]), `LlamaAttackWolfGoal` @2
        // — `super(llama, Wolf.class, 16, false, true, sel)`
        // (`Llama`): 16 is the RANDOM INTERVAL, mustSee=false,
        // mustReach=true. Its `getFollowDistance()` override multiplies the
        // `FOLLOW_RANGE` attribute by 0.25 (`Llama`), so the
        // wolf search runs inside a quarter of the 16-block range — 4 blocks,
        // which is what the `RangedAttackGoal`'s 20-block radius never has to
        // bridge. The `!isTame()` selector (`Llama`) is not
        // expressible here (the targeting snapshot has no wolf-tame bit), so
        // a llama also targets tamed wolves.
        mob.ai
            .targets
            .add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new()).with_stop_on_spit()));
        if let Some(wolf) = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:wolf")
        {
            mob.ai.targets.add_goal(
                2,
                Box::new(
                    NearestAttackableTargetGoal::with_interval(
                        TargetKind::TypeId(wolf as u16),
                        16,
                        false,
                        true,
                    )
                    .with_follow_distance_scale(0.25),
                ),
            );
        }
        return;
    }
    // `AbstractHorse.registerGoals` (`AbstractHorse`):
    // `Breed` 2, `FollowParent` 4, `Stroll` 0.7 @6,
    // `LookAtPlayer` 6.0 @7, `RandomLookAround` 8.
    goals.add_goal(2, Box::new(BreedGoal::for_family(equine_family_ids(), 1.0)));
    goals.add_goal(4, Box::new(FollowParentGoal::new(1.0)));
    goals.add_goal(
        6,
        Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(0.7, 0.001)),
    );
    goals.add_goal(7, Box::new(LookAtPlayerGoal::new(6.0)));
    goals.add_goal(8, Box::new(RandomLookAroundGoal::new()));
    // `Mob.addBehaviourGoals` (`AbstractHorse`):
    // `Float` 0, `MountPanic` 1.2 @1, `Tempt` (horse items) 1.25 @3.
    goals.add_goal(0, Box::new(FloatGoal::new()));
    goals.add_goal(1, Box::new(mc_ai::goals::PanicGoal::new(1.2)));
    goals.add_goal(3, Box::new(TemptGoal::new(1.25, horse_tempt_item, false)));
}

/// `AbstractHorse.mobInteract` (`AbstractHorse`)
/// + `Horse.mobInteract` (`Horse`) +
/// `AbstractChestedHorse.mobInteract`
/// (`AbstractChestedHorse`, inherited by
/// `Llama`/`TraderLlama`: neither overrides `mobInteract`).
///
/// Order: (1) a vehicle/baby → the `super.mobInteract` feed
/// flow; (2) tamed + sneak → `openCustomInventoryScreen`;
/// (3) the held item's `interactLivingEntity` (food, untamed
/// chested-horse `makeMad`, chest, body armor, carpet);
/// (4) untamed `Horse`/`ZombieHorse` + non-food item
/// → `makeMad`; (5) else `doPlayerRide`.
pub fn mob_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
) -> InteractionResult {
    let Some(name) = interact::mob_name(server, eid) else {
        return InteractionResult::Pass;
    };
    let (is_vehicle, is_baby) = match interact::mob_ref(server, eid) {
        Some(m) => (
            passengers::is_riding(server, eid),
            m.age < 0,
        ),
        None => return InteractionResult::Pass,
    };
    // `AbstractHorse.mobInteract`'s first gate.
    if is_vehicle || is_baby {
        if let Some(result) = item_interact(server, player_id, eid, hand) {
            return result;
        }
        return InteractionResult::Pass;
    }
    // Tamed + sneaking → `openCustomInventoryScreen`
    // (`AbstractHorse`).
    if interact::player_sneaking(server, player_id) && is_tamed(server, eid) {
        return open_mount_inventory(server, player_id, eid);
    }
    // `ItemStack.interactLivingEntity` (`AbstractHorse`)
    // — the food/chest/armor flows.
    if let Some(result) = item_interact(server, player_id, eid, hand) {
        return result;
    }
    // Untamed horse offered a non-food item → `makeMad`
    // (`Horse`, `ZombieHorse`).
    if matches!(name, "minecraft:horse" | "minecraft:zombie_horse") && !is_tamed(server, eid) {
        let stack = interact::held_stack(server, player_id, hand);
        if !stack.is_empty() && !horse_food(stack.item) && !horse_tempt_item(stack.item) {
            make_mad(server, eid);
            return InteractionResult::Success;
        }
    }
    // `Camel.mobInteract` (`Camel`, 26.3) is NOT the horse flow:
    // an empty-handed/secondary-use click is not a ride for a camel, and the
    // ride only happens under two passengers and a non-baby
    // which 26.3 turned into an explicit `CONSUME` arm followed
    // by a `FAIL` fallthrough. The port's shared `do_player_ride` tail is the
    // horse's (`AbstractHorse`: `SUCCESS`), so a camel must take
    // this branch instead.
    if name == "minecraft:camel" {
        let passengers = server
            .entity_of(eid)
            .map(|e| e.passengers.len())
            .unwrap_or(0);
        let is_baby = interact::mob_ref(server, eid).is_some_and(|m| m.age < 0);
        if !is_baby && passengers < 2 {
            do_player_ride(server, player_id, eid);
            return InteractionResult::Consume;
        }
        // `this.isBaby() && player.isHolding(GOLDEN_DANDELION)` falls through
        // to `super.mobInteract`, which the port models as `Pass` (the animal
        // feed flow already ran through `item_interact` above).
        return InteractionResult::Fail;
    }
    // `doPlayerRide` (`AbstractHorse`).
    do_player_ride(server, player_id, eid)
}

/// `Camel.mobInteract` (26.3 `Camel`); `CamelHusk` inherits it
/// (`CamelHusk`). Unlike the `AbstractHorse` flow above, the sneak
/// opens the inventory with no tame check, the held item's
/// `interactLivingEntity` and `isFood` run first, a camel with room for a rider
/// answers `CONSUME` after mounting, and a refused click is `FAIL`. A baby
/// holding a golden dandelion falls through `super.mobInteract`
/// (`AbstractHorse` → `Animal` →
/// `AgeableMob`).
pub fn camel_mob_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
) -> InteractionResult {
    let Some(is_baby) = interact::mob_ref(server, eid).map(|m| m.age < 0) else {
        return InteractionResult::Pass;
    };
    // `player.isSecondaryUseActive() && !isBaby()` → `openCustomInventoryScreen`
    // (`Camel`); no `isTamed` gate on this path.
    if interact::player_sneaking(server, player_id) && !is_baby {
        beichen_gameplay_world::vehicle::interact::open_mount_inventory_menu(server, player_id, eid);
        return InteractionResult::SuccessServer;
    }
    // `ItemStack.interactLivingEntity` then `isFood` → `fedFood`
    // (`Camel`): `item_interact` carries the saddle and the
    // `CAMEL_FOOD` / `CAMEL_HUSK_FOOD` flows.
    if let Some(result) = item_interact(server, player_id, eid, hand) {
        return result;
    }
    // `getPassengers().size() < 2 && !isBaby()` → `doPlayerRide`, then
    // `CONSUME` whatever the mount did (`Camel`).
    let passengers = server.entity_of(eid).map_or(0, |e| e.passengers.len());
    if passengers < 2 && !is_baby {
        do_player_ride(server, player_id, eid);
        return InteractionResult::Consume;
    }
    // `isBaby() && player.isHolding(GOLDEN_DANDELION)` → `super.mobInteract`
    // (`Camel`). `isHolding` tests both hands
    // (`LivingEntity`); `AgeableMob` then reads the clicked hand
    // (`try_golden_dandelion`) and falls through to `Mob.mobInteract` = PASS
    // (`Mob`).
    let holding_dandelion = (0..=1u8).any(|h| {
        interact::held_stack(server, player_id, h).item.name() == "minecraft:golden_dandelion"
    });
    if is_baby && holding_dandelion {
        if interact::try_golden_dandelion(server, player_id, eid, hand) {
            return InteractionResult::Success;
        }
        return InteractionResult::Pass;
    }
    InteractionResult::Fail
}

/// The held-item flows shared by the equine family: horse
/// food (`handleEating`), the chest equip
/// (`AbstractChestedHorse`), the body-armor equip
/// (`AbstractHorse.mobInteract`'s `canUseSlot(BODY)` arm),
/// and llama carpet.
fn item_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
) -> Option<InteractionResult> {
    let name = interact::mob_name(server, eid)?;
    let stack = interact::held_stack(server, player_id, hand);
    if stack.is_empty() {
        return None;
    }
    // `ItemStack.interactLivingEntity` → `Equippable.interact`
    // (`AbstractHorse`): the saddle equip.
    // `AbstractHorse.getEquipSound` = `HORSE_SADDLE`
    // (`AbstractHorse`); `Camel.getSaddleSound` =
    // `CAMEL_SADDLE` (`Camel`).
    // `AbstractHorse.isTamed()` also gates the saddle slot: an untamed horse
    // refuses the saddle and its `mobInteract` takes the `makeMad` arm
    // (`Horse.mobInteract`), so nothing is silently equipped.
    if stack.item.name() == "minecraft:saddle"
        && is_tamed(server, eid)
        && !is_saddled(server, eid)
        && equip_saddle(server, player_id, eid, hand, name)
    {
        return Some(InteractionResult::Success);
    }
    // Food: `handleEating` (`AbstractHorse`).
    let is_food = match name {
        "minecraft:llama" | "minecraft:trader_llama" => llama_food(stack.item),
        // `Camel.isFood` = `ItemTags.CAMEL_FOOD` (cactus)
        // (`Camel`).
        "minecraft:camel" => mc_data::tags::item_contains("minecraft:camel_food", stack.item.0),
        // `CamelHusk.isFood` = `ItemTags.CAMEL_HUSK_FOOD`
        // (`CamelHusk`).
        "minecraft:camel_husk" => {
            mc_data::tags::item_contains("minecraft:camel_husk_food", stack.item.0)
        }
        _ => horse_food(stack.item),
    };
    if is_food {
        return Some(handle_eating(server, player_id, eid, hand));
    }
    // `AbstractChestedHorse.mobInteract` (`AbstractChestedHorse`): the food arm ran
    // above; then `!isTamed()` → `makeMad` + SUCCESS, then `!hasChest() && CHEST` →
    // `equipChest`. `Donkey`/`Mule` add nothing to it, and `Llama`/`TraderLlama` do
    // not override `mobInteract` in 26.3 (no `mobInteract` in `Llama`), so every chested
    // species rears at ANY held item while untamed; the llama carpet (BODY) arm below is only
    // reached by a tamed mount, through `super.mobInteract`'s `isEquippableInSlot(BODY)` arm.
    if matches!(name, "minecraft:donkey" | "minecraft:mule") {
        if !is_tamed(server, eid) {
            make_mad(server, eid);
            return Some(InteractionResult::Success);
        }
        if !has_chest(server, eid) && stack.item.name() == "minecraft:chest" {
            equip_chest(server, player_id, eid, hand);
            return Some(InteractionResult::Success);
        }
        return None;
    }
    // The llama's chest + carpet arms: same `AbstractChestedHorse` untamed/chest pair, then the
    // body slot. The carpet check goes through the stack's `equippable` component
    // (`Equippable.llamaSwag`: slot BODY, allowed entities LLAMA/TRADER_LLAMA,
    // `Equippable`), the same `isEquippableInSlot(stack, BODY)` the horse armour path
    // uses; a moss/pale moss carpet has no `equippable` component (`Items`) and is
    // NOT llama equipment.
    if matches!(name, "minecraft:llama" | "minecraft:trader_llama") {
        if !is_tamed(server, eid) {
            make_mad(server, eid);
            return Some(InteractionResult::Success);
        }
        if !has_chest(server, eid) && stack.item.name() == "minecraft:chest" {
            equip_chest(server, player_id, eid, hand);
            return Some(InteractionResult::Success);
        }
        if equip_body(server, player_id, eid, hand, name) {
            return Some(InteractionResult::Success);
        }
        return None;
    }
    // Body armor (`AbstractHorse.mobInteract`, `AbstractHorse`): see [`equip_body`].
    if equip_body(server, player_id, eid, hand, name) {
        return Some(InteractionResult::Success);
    }
    None
}

/// `Equippable.interact`'s saddle equip: consumes the held saddle
/// and plays the per-type saddle sound.
fn equip_saddle(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
    name: &str,
) -> bool {
    if !is_tamed(server, eid) {
        return false;
    }
    let stack = interact::held_stack(server, player_id, hand);
    let Some(m) = interact::mob_mut(server, eid) else { return false };
    if !m.living.equipment[SLOT_SADDLE].is_empty() {
        return false;
    }
    interact::equip_slot_one(m, SLOT_SADDLE, stack);
    crate::mobs::broadcast_mob_equipment(server, eid);
    interact::use_player_item(server, player_id, hand);
    let sound = if name == "minecraft:camel" {
        "minecraft:entity.camel.saddle"
    } else {
        "minecraft:entity.horse.saddle"
    };
    interact::play_mob_sound_default(server, eid, sound);
    true
}

/// `AbstractHorse.handleEating` (`AbstractHorse`):
/// the per-food heal/age/temper table, gated exactly as vanilla
/// (`heal` only while hurt; `ageUp` only for a baby; `temper`
/// only when the item was used or the horse is untamed and the
/// temper is below the max). `fedFood`'s success result and the
/// item consumption live in the caller.
///
/// `Llama.handleEating` (`Llama`) narrows the table
/// to wheat/hay; `Camel.handleEating` (`Camel`) is
/// the flat heal 2 / age 10 / love form. The `getEatingSound`
/// per-type names: horse `HORSE_EAT` (`Horse`,
/// babies `entity.baby_horse.eat`), donkey `DONKEY_EAT`
/// (`Donkey`), mule `MULE_EAT` (`Mule`),
/// zombie horse `ZOMBIE_HORSE_EAT` (`ZombieHorse`),
/// llama `LLAMA_EAT` (`Llama`), camel `CAMEL_EAT`
/// (`Camel`); the skeleton horse keeps the
/// `AbstractHorse` null sound.
fn handle_eating(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
) -> InteractionResult {
    let item = interact::held_stack(server, player_id, hand).item.name().to_string();
    let name = interact::mob_name(server, eid).unwrap_or("");
    let camel = name == "minecraft:camel";
    let llama = name == "minecraft:llama" || name == "minecraft:trader_llama";
    // (heal, ageUpSeconds, temper) — `AbstractHorse`
    // (`Llama`, `Camel`).
    let (heal, age_secs, temper, love) = if camel {
        // `Camel.handleEating`: heal 2, `ageUp(10)` (ticks).
        (if item == "minecraft:cactus" { 2.0 } else { 0.0 }, 0, 0, false)
    } else if llama {
        // `Llama.handleEating`: wheat/hay only.
        match item.as_str() {
            "minecraft:wheat" => (2.0, 10, 3, false),
            "minecraft:hay_block" => (10.0, 90, 6, true),
            _ => return InteractionResult::Pass,
        }
    } else {
        match item.as_str() {
            "minecraft:wheat" => (2.0, 20, 3, false),
            "minecraft:sugar" => (1.0, 30, 3, false),
            "minecraft:hay_block" => (20.0, 180, 0, false),
            "minecraft:apple" => (3.0, 60, 3, false),
            "minecraft:red_mushroom" => (3.0, 0, 3, false),
            "minecraft:carrot" => (3.0, 60, 3, false),
            "minecraft:golden_carrot" => (4.0, 60, 5, true),
            "minecraft:golden_apple" | "minecraft:enchanted_golden_apple" => {
                (10.0, 240, 10, true)
            }
            _ => return InteractionResult::Pass,
        }
    };
    let (is_baby, is_tamed_now, hurt, in_love, age_locked) = {
        let Some(m) = interact::mob_mut(server, eid) else {
            return InteractionResult::Pass;
        };
        let max_health = m.living.max_health();
        (
            m.age < 0,
            variant_is_tamed(m),
            m.living.health < max_health,
            m.in_love > 0,
            m.age_locked,
        )
    };
    let mut item_used = false;
    if hurt && heal > 0.0 {
        crate::mobs::heal_mob(server, eid, heal);
        item_used = true;
    }
    if is_baby && age_secs > 0 && !age_locked {
        if let Some(m) = interact::mob_mut(server, eid) {
            crate::mobs::age_up(m, age_secs, true);
        }
        item_used = true;
    }
    if camel && is_baby {
        if let Some(m) = interact::mob_mut(server, eid) {
            crate::mobs::age_up(m, 10, true);
        }
        item_used = true;
    }
    if love && !is_baby && is_tamed_now && !in_love {
        let cause = server.players().players.get(&player_id).map(|p| p.identity.uuid);
        interact::set_in_love(server, eid, 600, cause);
        item_used = true;
    }
    let max = max_temper(server, eid);
    if temper > 0 && (item_used || !is_tamed_now) && get_temper(server, eid) < max {
        modify_temper(server, eid, temper);
        item_used = true;
    }
    if !item_used {
        // `fedFood` → `PASS` without consuming.
        return InteractionResult::Pass;
    }
    // `eating()` → `playEatingSound()` (`Mob`; the skeleton
    // horse's sound is null and stays silent).
    let eat_sound = match name {
        "minecraft:horse" if is_baby => Some("minecraft:entity.baby_horse.eat"),
        "minecraft:horse" => Some("minecraft:entity.horse.eat"),
        "minecraft:donkey" => Some("minecraft:entity.donkey.eat"),
        "minecraft:mule" => Some("minecraft:entity.mule.eat"),
        "minecraft:zombie_horse" => Some("minecraft:entity.zombie_horse.eat"),
        "minecraft:llama" | "minecraft:trader_llama" => Some("minecraft:entity.llama.eat"),
        "minecraft:camel" => Some("minecraft:entity.camel.eat"),
        _ => None,
    };
    if let Some(sound) = eat_sound {
        interact::play_mob_sound_default(server, eid, sound);
    }
    interact::use_player_item(server, player_id, hand);
    InteractionResult::SuccessServer
}

/// `AbstractHorse.doPlayerRide` (`AbstractHorse`):
/// `setEating(false)`, clear standing, `player.startRiding`.
fn do_player_ride(server: &mut beichen_state::ServerState, player_id: i32, eid: i32) -> InteractionResult {
    if let Some(m) = interact::mob_mut(server, eid) {
        set_eating(m, false);
        set_standing(m, false);
    }
    if passengers::mount(server, player_id, eid) {
        return InteractionResult::SuccessServer;
    }
    InteractionResult::Pass
}

/// `AbstractHorse.openCustomInventoryScreen`
/// (`AbstractHorse`): a tamed horse opens the
/// mount inventory menu.
fn open_mount_inventory(server: &mut beichen_state::ServerState, player_id: i32, eid: i32) -> InteractionResult {
    if !is_tamed(server, eid) {
        return InteractionResult::Pass;
    }
    beichen_gameplay_world::vehicle::interact::open_mount_inventory_menu(server, player_id, eid);
    InteractionResult::SuccessServer
}

/// `AbstractChestedHorse.equipChest`
/// (`AbstractChestedHorse`): `setChest(true)`,
/// the chest-equips sound, consume the held chest.
fn equip_chest(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) {
    set_chested(server, eid, true);
    interact::play_mob_sound_default(server, eid, "minecraft:entity.donkey.chest");
    interact::use_player_item(server, player_id, hand);
}

/// `AbstractHorse.mobInteract`'s body-armour/swag arm (`AbstractHorse`):
/// `isEquippableInSlot(itemStack, EquipmentSlot.BODY)` — the stack's `equippable` slot is BODY and
/// its `allowed_entities` holder set accepts this mob (`LivingEntity.isEquippableInSlot`,
/// `LivingEntity`) — and `!isWearingBodyArmor()`. The equip consumes exactly one
/// item (`equipBodyArmor` / `Equippable.equipOnTarget`, `AbstractHorse`) and the
/// consumed stack goes to the slot as-is.
///
/// Vanilla only reaches this arm for a TAMED ADULT on foot: `Horse.mobInteract`
/// (`Horse`) and `ZombieHorse.mobInteract` (`ZombieHorse`) send an
/// untamed mount holding a non-food item to `makeMad` before `super.mobInteract`, and
/// `AbstractHorse.mobInteract`'s first gate (`AbstractHorse`) sends a baby or a
/// ridden mount to `Animal.mobInteract`, which equips nothing. Returns true when equipped.
fn equip_body(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8, name: &str) -> bool {
    let stack = interact::held_stack(server, player_id, hand);
    if beichen_menu::equippable_slot_of(&stack) != Some(mc_protocol::item::EquipmentSlot::Body)
        || !beichen_menu::equippable_allows_entity(&stack, name)
    {
        return false;
    }
    let can_equip = interact::mob_ref(server, eid).is_some_and(|m| {
        !m.living.dead
            && m.living.health > 0.0
            && m.age >= 0
            && m.living.equipment[SLOT_BODY].is_empty()
            && variant_is_tamed(m)
            && !passengers::is_riding(server, eid)
    });
    if !can_equip {
        return false;
    }
    // `Equippable.equipSound()`: the component's own sound (llama swag, horse armour), else the
    // species default the port had.
    let sound = beichen_menu::equippable_equip_sound(&stack).unwrap_or_else(|| {
        if matches!(name, "minecraft:llama" | "minecraft:trader_llama") {
            "minecraft:entity.llama.swag".to_string()
        } else {
            "minecraft:entity.horse.armor".to_string()
        }
    });
    let Some(m) = interact::mob_mut(server, eid) else { return false };
    interact::equip_slot_one(m, SLOT_BODY, stack);
    crate::mobs::broadcast_mob_equipment(server, eid);
    interact::use_player_item(server, player_id, hand);
    interact::play_mob_sound_default(server, eid, &sound);
    true
}

// ---------------------------------------------------------------------------
// synched-flag accessors over the `MobVariant` horse arms
// (`AbstractHorse.setFlag`, `AbstractHorse`)
// ---------------------------------------------------------------------------

/// `AbstractHorse.isTamed`.
pub fn variant_is_tamed(m: &MobData) -> bool {
    match &m.variant {
        MobVariant::Horse { tame, .. }
        | MobVariant::Donkey { tame, .. }
        | MobVariant::Mule { tame, .. }
        | MobVariant::SkeletonHorse { tame, .. }
        | MobVariant::ZombieHorse { tame, .. }
        | MobVariant::Llama { tame, .. }
        | MobVariant::TraderLlama { tame, .. } => *tame,
        // `Camel.isTamed` is hardcoded true (`Camel`).
        MobVariant::Camel { ..  } | MobVariant::CamelHusk { ..  } => true,
        _ => false,
    }
}

/// `AbstractHorse.isTamed` over a live store entity.
pub fn is_tamed(server: &beichen_state::ServerState, eid: i32) -> bool {
    interact::mob_ref(server, eid).is_some_and(variant_is_tamed)
}

/// `AbstractHorse.setTamed` + the synched write.
fn set_tamed(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    if let Some(m) = interact::mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Horse { tame, .. }
            | MobVariant::Donkey { tame, .. }
            | MobVariant::Mule { tame, .. }
            | MobVariant::SkeletonHorse { tame, .. }
            | MobVariant::ZombieHorse { tame, .. }
            | MobVariant::Llama { tame, .. }
            | MobVariant::TraderLlama { tame, .. }
            | MobVariant::Camel { tame, ..  } | MobVariant::CamelHusk { tame, ..  } => *tame = value,
            _ => {}
        }
    }
    push_flags(server, eid);
}

/// `AbstractHorse.setOwner`.
fn set_owner_field(server: &mut beichen_state::ServerState, eid: i32, owner: Uuid) {
    if let Some(m) = interact::mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Horse { owner: o, .. }
            | MobVariant::Donkey { owner: o, .. }
            | MobVariant::Mule { owner: o, .. }
            | MobVariant::SkeletonHorse { owner: o, .. }
            | MobVariant::ZombieHorse { owner: o, .. }
            | MobVariant::Llama { owner: o, .. }
            | MobVariant::TraderLlama { owner: o, .. }
            | MobVariant::Camel { owner: o, ..  } | MobVariant::CamelHusk { owner: o, ..  } => *o = Some(owner),
            _ => {}
        }
    }
}

/// `AbstractHorse.modifyTemper`:
/// `setTemper(clamp(temper + delta, 0, maxTemper))`.
fn modify_temper(server: &mut beichen_state::ServerState, eid: i32, delta: i32) {
    let max = max_temper(server, eid);
    let now = get_temper(server, eid);
    let next = (now + delta).clamp(0, max);
    if let Some(m) = interact::mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Horse { temper, .. }
            | MobVariant::Donkey { temper, .. }
            | MobVariant::Mule { temper, .. }
            | MobVariant::SkeletonHorse { temper, .. }
            | MobVariant::ZombieHorse { temper, .. }
            | MobVariant::Llama { temper, .. }
            | MobVariant::TraderLlama { temper, .. }
            | MobVariant::Camel { temper, ..  } | MobVariant::CamelHusk { temper, ..  } => *temper = next,
            _ => {}
        }
    }
}

/// `AbstractHorse.getTemper`.
fn get_temper(server: &beichen_state::ServerState, eid: i32) -> i32 {
    match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Horse { temper, .. } | MobVariant::Donkey { temper, .. }
            | MobVariant::Mule { temper, .. } | MobVariant::SkeletonHorse { temper, .. }
            | MobVariant::ZombieHorse { temper, .. } | MobVariant::Llama { temper, .. }
            | MobVariant::TraderLlama { temper, .. } | MobVariant::Camel { temper, ..  } | MobVariant::CamelHusk { temper, ..  }) => *temper,
        _ => 0,
    }
}

/// `AbstractHorse.getMaxTemper` = 100; llama =
/// 30 (`Llama`).
fn max_temper(server: &beichen_state::ServerState, eid: i32) -> i32 {
    match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Llama { .. } | MobVariant::TraderLlama { .. }) => 30,
        _ => 100,
    }
}

/// `AbstractHorse.setEating`.
fn set_eating(m: &mut MobData, value: bool) {
    match &mut m.variant {
        MobVariant::Horse { eating, .. }
        | MobVariant::Donkey { eating, .. }
        | MobVariant::Mule { eating, .. }
        | MobVariant::SkeletonHorse { eating, .. }
        | MobVariant::ZombieHorse { eating, .. }
        | MobVariant::Llama { eating, .. }
        | MobVariant::TraderLlama { eating, .. }
        | MobVariant::Camel { eating, ..  } | MobVariant::CamelHusk { eating, ..  } => *eating = value,
        _ => {}
    }
}

/// `AbstractHorse.setStanding`.
fn set_standing(m: &mut MobData, value: bool) {
    match &mut m.variant {
        MobVariant::Horse { standing, .. }
        | MobVariant::Donkey { standing, .. }
        | MobVariant::Mule { standing, .. }
        | MobVariant::SkeletonHorse { standing, .. }
        | MobVariant::ZombieHorse { standing, .. }
        | MobVariant::Llama { standing, .. }
        | MobVariant::TraderLlama { standing, .. }
        | MobVariant::Camel { standing, ..  } | MobVariant::CamelHusk { standing, ..  } => *standing = value,
        _ => {}
    }
}

/// `AbstractChestedHorse.getSlot(499).set(chest)` from a dispenser (`DispenseItemBehavior:…`, the CHEST entry): a
/// tamed chested-capable mob that has no chest takes one, with the equip sound. Returns whether it took it.
pub fn equip_dispensed_chest(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let chestable = matches!(
        interact::mob_ref(server, eid).map(|m| &m.variant),
        Some(MobVariant::Donkey { .. } | MobVariant::Mule { .. } | MobVariant::Llama { .. } | MobVariant::TraderLlama { .. })
    );
    let alive = interact::mob_ref(server, eid).is_some_and(|m| !m.living.dead && m.living.health > 0.0);
    if !chestable || !alive || has_chest(server, eid) || !is_tamed(server, eid) {
        return false;
    }
    set_chested(server, eid, true);
    interact::play_mob_sound_default(server, eid, "minecraft:entity.donkey.chest");
    true
}

/// `AbstractChestedHorse.hasChest`.
fn has_chest(server: &beichen_state::ServerState, eid: i32) -> bool {
    match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Donkey { chested, .. } | MobVariant::Mule { chested, .. }
            | MobVariant::Llama { chested, .. } | MobVariant::TraderLlama { chested, .. }) => *chested,
        _ => false,
    }
}

/// `AbstractChestedHorse.setChest`.
fn set_chested(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    if let Some(m) = interact::mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Donkey { chested, .. }
            | MobVariant::Mule { chested, .. }
            | MobVariant::Llama { chested, .. }
            | MobVariant::TraderLlama { chested, .. } => *chested = value,
            _ => {}
        }
    }
    push_flags(server, eid);
}

/// `AbstractHorse.makeMad`: `standIfPossible` (clears eating, sets standing
/// and `stand_counter = 20`), pushes metadata 18, plays the species angry sound
/// when one exists, and broadcasts the mad entity event 6.
fn make_mad(server: &mut beichen_state::ServerState, eid: i32) {
    let name = if let Some(m) = interact::mob_mut(server, eid) {
        stand_if_possible(m);
        Some(m.type_name())
    } else {
        None
    };
    push_flags(server, eid);
    if let Some(sound) = name.and_then(|n| match n {
        "minecraft:horse" => Some("minecraft:entity.horse.angry"),
        "minecraft:donkey" => Some("minecraft:entity.donkey.angry"),
        "minecraft:mule" => Some("minecraft:entity.mule.angry"),
        "minecraft:llama" | "minecraft:trader_llama" => Some("minecraft:entity.llama.angry"),
        _ => None,
    }) {
        interact::play_mob_sound_default(server, eid, sound);
    }
    crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::TAMING_FAILED);
}

/// `AbstractHorse.tameWithName` (`AbstractHorse`):
/// `setOwner`, `setTamed`, the tame entity event 7.
fn tame_with_name(server: &mut beichen_state::ServerState, eid: i32, player: i32) {
    if let Some(u) = server.players().players.get(&player).map(|p| p.identity.uuid) {
        set_owner_field(server, eid, u);
    }
    set_tamed(server, eid, true);
    crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::TAMING_SUCCEEDED);
}

/// The `AbstractHorse` flags byte (metadata 18) push
/// (`SynchedEntityData.set` semantics — pushed on every
/// call; the encoder only writes changed metadata).
fn push_flags(server: &mut beichen_state::ServerState, eid: i32) {
    let byte = match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Horse { tame, bred, eating, standing, mouth_open, .. }
            | MobVariant::Donkey { tame, bred, eating, standing, mouth_open, .. }
            | MobVariant::Mule { tame, bred, eating, standing, mouth_open, .. }
            | MobVariant::SkeletonHorse { tame, bred, eating, standing, mouth_open, .. }
            | MobVariant::ZombieHorse { tame, bred, eating, standing, mouth_open, .. }
            | MobVariant::Llama { tame, bred, eating, standing, mouth_open, .. }
            | MobVariant::TraderLlama { tame, bred, eating, standing, mouth_open, .. }
            | MobVariant::Camel { tame, bred, eating, standing, mouth_open, ..  } | MobVariant::CamelHusk { tame, bred, eating, standing, mouth_open, ..  }) => {
            crate::mobs::horse_flags(*tame, *bred, *eating, *standing, *mouth_open)
        }
        _ => return,
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18,
            mc_protocol::metadata::EntityDataValue::Byte(byte),
        ));
    }
}

// ---------------------------------------------------------------------------
// customServerAiStep — the RunAroundLikeCrazy taming roll
// (`RunAroundLikeCrazyGoal`)
// ---------------------------------------------------------------------------

/// The `custom_server_ai_step` entry: gates [`taming_step`] on
/// the live type name (called for every mob, so non-equine
/// types return immediately).
pub fn taming_step_for(server: &mut beichen_state::ServerState, eid: i32) {
    let horse = matches!(
        interact::mob_name(server, eid),
        Some(
            "minecraft:horse"
                | "minecraft:donkey"
                | "minecraft:mule"
                | "minecraft:skeleton_horse"
                | "minecraft:zombie_horse"
                | "minecraft:llama"
                | "minecraft:trader_llama"
                | "minecraft:camel"
        )
    );
    if horse {
        taming_step(server, eid);
    }
}

/// `TraderLlama.customServerAiStep` (`TraderLlama`):
/// `if (despawnDelay > 0 && !isTame() && !isLeashed()
/// && --despawnDelay == 0) discard()`. A tamed or leashed
/// llama (e.g. one leashed to its wandering trader) never
/// counts down. Returns `true` when the llama was discarded.
fn trader_llama_despawn_tick(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let next = {
        let Some(m) = interact::mob_ref(server, eid) else { return false };
        let MobVariant::TraderLlama { tame, despawn_delay, .. } = &m.variant else {
            return false;
        };
        if *tame
            || *despawn_delay <= 0
            || m.leash.as_ref().is_some_and(|l| l.is_leashed())
        {
            return false;
        }
        despawn_delay - 1
    };
    if let Some(m) = interact::mob_mut(server, eid) {
        if let MobVariant::TraderLlama { despawn_delay, .. } = &mut m.variant {
            *despawn_delay = next;
        }
    }
    if next == 0 {
        crate::entities::remove_entity(server, eid);
        return true;
    }
    false
}

/// The per-tick `AbstractHorse.tick` bookkeeping
/// (`AbstractHorse`): the `standCounter` countdown
/// (`if (standCounter > 0 && --standCounter <= 0) clearStanding()`).
/// The trader llama's `DespawnDelay` countdown (above, a no-op for
/// every other equine) runs first. On the parallel path this entry is
/// reached for trader llamas only via Stage 0 `pre_tick` routing
/// (`needs_stage0_pre_tick` in `mobs/parallel.rs`) — the pure-local
/// parallel stand countdown covers every other equine arm.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    if trader_llama_despawn_tick(server, eid) {
        return;
    }
    let counter = {
        let Some(m) = interact::mob_ref(server, eid) else { return };
        match &m.variant {
            MobVariant::Horse { stand_counter, .. }
            | MobVariant::Donkey { stand_counter, .. }
            | MobVariant::Mule { stand_counter, .. }
            | MobVariant::SkeletonHorse { stand_counter, .. }
            | MobVariant::ZombieHorse { stand_counter, .. }
            | MobVariant::Llama { stand_counter, .. }
            | MobVariant::TraderLlama { stand_counter, .. }
            | MobVariant::Camel { stand_counter, ..  } | MobVariant::CamelHusk { stand_counter, ..  } => *stand_counter,
            _ => return,
        }
    };
    if counter <= 0 {
        return;
    }
    // `if (standCounter > 0 && --standCounter <= 0) clearStanding()`.
    let next = counter - 1;
    let mut cleared = false;
    if let Some(m) = interact::mob_mut(server, eid) {
        if let MobVariant::Horse { stand_counter, standing, .. }
        | MobVariant::Donkey { stand_counter, standing, .. }
        | MobVariant::Mule { stand_counter, standing, .. }
        | MobVariant::SkeletonHorse { stand_counter, standing, .. }
        | MobVariant::ZombieHorse { stand_counter, standing, .. }
        | MobVariant::Llama { stand_counter, standing, .. }
        | MobVariant::TraderLlama { stand_counter, standing, .. }
        | MobVariant::Camel { stand_counter, standing, ..  } | MobVariant::CamelHusk { stand_counter, standing, ..  } = &mut m.variant
        {
            *stand_counter = next;
            if next <= 0 {
                // `clearStanding` (`AbstractHorse`).
                *standing = false;
                cleared = true;
            }
        }
    }
    if cleared {
        push_flags(server, eid);
    }
}

/// The `RunAroundLikeCrazy` roll against the live `MobData`,
/// run from `custom_server_ai_step`:
///
/// ```java
/// // RunAroundLikeCrazyGoal.canUse
/// if (!this.horse.isMobControlled() && !this.horse.isTamed()
///         && this.horse.isVehicle()) { ... }
/// // tick — every adjustedTickDelay(50) ticks:
/// if (this.horse.random.nextInt(this.horse.getMaxTemper()) < this.horse.getTemper())
///     this.horse.tameWithName(player);
/// else { this.horse.modifyTemper(5); this.horse.ejectPassengers();
///        this.horse.makeMad(); }
/// ```
///
/// The goal runtime cannot read the variant's tame/temper
/// fields through `PathMob`, so the whole roll — including
/// the 50-tick delay — runs here. `stand_counter` (an
/// otherwise-unused plain field on the horse arms) holds the
/// countdown.
pub fn taming_step(server: &mut beichen_state::ServerState, eid: i32) {
    // `canUse`: `!isMobControlled() && !isTamed() && isVehicle()`.
    // `isMobControlled` is false for an untamed horse (the
    // controlling-passenger gate requires a saddled mount,
    // and a saddled horse is tame by construction).
    let (untamed, mounted) = match interact::mob_ref(server, eid) {
        Some(m) => (!variant_is_tamed(m), passengers::is_riding(server, eid)),
        None => return,
    };
    if !untamed || !mounted {
        return;
    }
    // The 50-tick `adjustedTickDelay(50)` countdown.
    let due = {
        let Some(m) = interact::mob_mut(server, eid) else { return };
        let counter = match &mut m.variant {
            MobVariant::Horse { taming_counter, .. }
            | MobVariant::Donkey { taming_counter, .. }
            | MobVariant::Mule { taming_counter, .. }
            | MobVariant::SkeletonHorse { taming_counter, .. }
            | MobVariant::ZombieHorse { taming_counter, .. }
            | MobVariant::Llama { taming_counter, .. }
            | MobVariant::TraderLlama { taming_counter, .. }
            | MobVariant::Camel { taming_counter, ..  } | MobVariant::CamelHusk { taming_counter, ..  } => taming_counter,
            _ => return,
        };
        *counter += 1;
        if *counter >= 50 {
            *counter = 0;
            true
        } else {
            false
        }
    };
    if !due {
        return;
    }
    let Some(player) = server
        .entity_of(eid)
        .and_then(|e| e.passengers.first().copied())
        .filter(|p| server.players().players.contains_key(p))
    else {
        return;
    };
    // `random.nextInt(maxTemper) < temper`.
    let max_temper = max_temper(server, eid);
    if max_temper <= 0 {
        return;
    }
    // `random.nextInt(maxTemper) < temper` — the horse's own `Entity.random`
    // stream (`RunAroundLikeCrazyGoal`, `Entity`).
    let Some(roll) = server.entity_random(eid).map(|rng| rng.next_int(max_temper)) else {
        return;
    };
    let temper = get_temper(server, eid);
    if roll < temper {
        tame_with_name(server, eid, player);
        return;
    }
    // `modifyTemper(5)`, eject, `makeMad` + event 6.
    modify_temper(server, eid, 5);
    passengers::eject_passengers(server, eid);
    make_mad(server, eid);
}

// ---------------------------------------------------------------------------
// the ride path — `travelRidden`'s server half
// (`LivingEntity`, `AbstractHorse`)
// ---------------------------------------------------------------------------

/// The `travelRidden` half for a horse-family mob with a
/// controlling player rider, run from `mobs/mod.rs::travel`
/// before the shared movement body:
///
/// ```java
/// // LivingEntity.travelRidden (LivingEntity)
/// Vec3 vec3 = this.getRiddenInput(...);   // (sideways, 0, forward)
/// this.tickRidden(controller, vec3);       // rotation
/// if (this.canSimulateMovement()) this.travel(vec3);
/// else this.setDeltaMovement(Vec3.ZERO);   // ← our case: the
///                                           //   rider is a live
///                                           //   client, so the
///                                           //   motion is
///                                           //   client-side
/// // LivingEntity.aiStep (LivingEntity) — the
/// // ridden branch REPLACES the AI travel.
/// ```
///
/// Returns true when a controlling player rider exists (the
/// caller must skip the shared travel body, mirroring the
/// ridden branch of `aiStep`); the rotation is applied and the
/// velocity zeroed, and the movement arrives via
/// `ServerboundMoveVehicle` (`handle_move_vehicle`).
pub fn travel_rodden(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some(player) = controlling_player_rider(server, eid) else {
        return false;
    };
    // `AbstractHorse.tickRidden` (`AbstractHorse`).
    tick_ridden(server, eid, player);
    // `setDeltaMovement(Vec3.ZERO)` — the client-authoritative
    // branch (`LivingEntity`), preserving any pending server-side impulse
    // (`needs_sync`) until the entity tracker broadcasts `SetEntityMotion`.
    let pending_impulse = server
        .players()
        .tracker
        .tracked
        .get(&eid)
        .is_some_and(|t| t.needs_sync);
    if !pending_impulse {
        if let Some(e) = server.entity_of_mut(eid) {
            e.vel = mc_data::math::Vec3::ZERO;
        }
    }
    true
}

/// `AbstractHorse.getControllingPassenger` (`AbstractHorse`):
/// the first passenger when `isSaddled` — the shared equine
/// gate (a saddled horse's first passenger controls it).
pub fn controlling_player_rider(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    let first = e.passengers.first().copied()?;
    if !server.players().players.contains_key(&first) {
        return None;
    }
    // `isSaddled` — the SADDLE equipment slot.
    let saddled = match &e.data {
        EntData::Mob(m) => !m.living.equipment[SLOT_SADDLE].is_empty(),
        _ => return None,
    };
    if !saddled {
        return None;
    }
    Some(first)
}

/// `AbstractHorse.tickRidden` (`AbstractHorse`)
/// rotation half: `getRiddenRotation` =
/// `(controller.xRot * 0.5F, controller.yRot)`.
///
/// The gallop-counter reset and the ground-jump execute live
/// inside `if (this.isLocalInstanceAuthoritative())`
/// — false for a mob ridden by a real client
/// (`Entity`; `Player.isClientAuthoritative()`
/// `Player`), so they are client-side and the
/// resulting motion arrives via `handle_move_vehicle`. The port
/// skips them, mirroring the server.
fn tick_ridden(server: &mut beichen_state::ServerState, eid: i32, player: i32) {
    // `getRiddenRotation`:
    // `(controller.xRot * 0.5, controller.yRot)`.
    let (x_rot, y_rot) = server
        .players().players
        .get(&player)
        .map(|p| (p.x_rot * 0.5, p.y_rot))
        .unwrap_or((0.0, 0.0));
    let Some(e) = server.entity_of_mut(eid) else { return };
    e.x_rot = x_rot;
    e.y_rot = y_rot;
}

/// `PlayerRideableJumping` gate for the eight equine types.
pub fn is_horse_family(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(
        interact::mob_ref(server, eid).map(|m| m.type_name()),
        Some(
            "minecraft:horse"
                | "minecraft:donkey"
                | "minecraft:mule"
                | "minecraft:skeleton_horse"
                | "minecraft:zombie_horse"
                | "minecraft:llama"
                | "minecraft:trader_llama"
                | "minecraft:camel"
        )
    )
}

/// `AbstractHorse.playJumpSound` (`AbstractHorse`) +
/// the per-type overrides: `Donkey` `DONKEY_JUMP`
/// (`Donkey`), `Mule` `MULE_JUMP`
/// (`Mule`), `SkeletonHorse` `SKELETON_HORSE_JUMP_WATER`
/// in water else the horse jump (`SkeletonHorse`).
fn play_jump_sound(server: &beichen_state::ServerState, eid: i32) {
    let name = interact::mob_ref(server, eid).map(|m| m.type_name());
    let sound = match name {
        Some("minecraft:donkey") => "minecraft:entity.donkey.jump",
        Some("minecraft:mule") => "minecraft:entity.mule.jump",
        Some("minecraft:skeleton_horse") if in_water(server, eid) => {
            "minecraft:entity.skeleton_horse.jump_water"
        }
        _ => "minecraft:entity.horse.jump",
    };
    interact::play_mob_sound(server, eid, sound, 0.4, 1.0);
}

/// `Entity.isInWater()` — water in the mob's lower blocks.
fn in_water(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    let (w, h) = mob.dims();
    let feet = mc_data::math::Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
    crate::mobs::fluid_state(&server.level(e.level).world, feet, w).0
}

/// `AbstractHorse.onPlayerJump` (`AbstractHorse`)
/// — `PlayerRideableJumping.onPlayerJump`: a negative jump
/// amount is 0; a saddled horse sets `allowStandSliding` +
/// stands; the pending scale is
/// `PlayerRideableJumping.getPlayerJumpPendingScale`
/// (`PlayerRideableJumping`: `>= 90` → 1.0, else
/// `0.4 + 0.4 * jumpAmount / 90`).
pub fn on_player_jump(server: &mut beichen_state::ServerState, eid: i32, jump_amount: i32) {
    if !can_jump(server, eid) {
        return;
    }
    let amount = jump_amount.max(0);
    {
        let Some(m) = interact::mob_mut(server, eid) else { return };
        match &mut m.variant {
            MobVariant::Horse { allow_stand_sliding, .. }
            | MobVariant::Donkey { allow_stand_sliding, .. }
            | MobVariant::Mule { allow_stand_sliding, .. }
            | MobVariant::SkeletonHorse { allow_stand_sliding, .. }
            | MobVariant::ZombieHorse { allow_stand_sliding, .. }
            | MobVariant::Llama { allow_stand_sliding, .. }
            | MobVariant::TraderLlama { allow_stand_sliding, .. }
            | MobVariant::Camel { allow_stand_sliding, ..  } | MobVariant::CamelHusk { allow_stand_sliding, ..  } => {
                *allow_stand_sliding = true;
            }
            _ => return,
        }
        stand_if_possible(m);
    }
    // `setFlag` syncs the standing bit (`AbstractHorse`).
    push_flags(server, eid);
    let scale = if amount >= 90 {
        1.0
    } else {
        0.4 + 0.4 * amount as f32 / 90.0
    };
    set_jump_pending(server, eid, scale);
}

/// `AbstractHorse.standIfPossible` (`AbstractHorse`)
/// → `setStanding(20)`: `setEating(false)`,
/// flag 32 true, `standCounter = 20`.
fn stand_if_possible(m: &mut MobData) {
    set_eating(m, false);
    set_standing(m, true);
    match &mut m.variant {
        MobVariant::Horse { stand_counter, .. }
        | MobVariant::Donkey { stand_counter, .. }
        | MobVariant::Mule { stand_counter, .. }
        | MobVariant::SkeletonHorse { stand_counter, .. }
        | MobVariant::ZombieHorse { stand_counter, .. }
        | MobVariant::Llama { stand_counter, .. }
        | MobVariant::TraderLlama { stand_counter, .. }
        | MobVariant::Camel { stand_counter, ..  } | MobVariant::CamelHusk { stand_counter, ..  } => *stand_counter = 20,
        _ => {}
    }
}

/// `AbstractHorse.canJump` (`AbstractHorse`):
/// `isSaddled()`.
pub fn can_jump(server: &beichen_state::ServerState, eid: i32) -> bool {
    is_saddled(server, eid)
}

/// `AbstractHorse.isSaddled` — the SADDLE equipment slot.
fn is_saddled(server: &beichen_state::ServerState, eid: i32) -> bool {
    interact::mob_ref(server, eid)
        .map(|m| !m.living.equipment[SLOT_SADDLE].is_empty())
        .unwrap_or(false)
}

/// `AbstractHorse.handleStartJump` (`AbstractHorse`):
/// `allowStandSliding = true`, `standIfPossible`,
/// `playJumpSound`.
pub fn handle_start_jump(server: &mut beichen_state::ServerState, eid: i32) {
    {
        let Some(m) = interact::mob_mut(server, eid) else { return };
        match &mut m.variant {
            MobVariant::Horse { allow_stand_sliding, .. }
            | MobVariant::Donkey { allow_stand_sliding, .. }
            | MobVariant::Mule { allow_stand_sliding, .. }
            | MobVariant::SkeletonHorse { allow_stand_sliding, .. }
            | MobVariant::ZombieHorse { allow_stand_sliding, .. }
            | MobVariant::Llama { allow_stand_sliding, .. }
            | MobVariant::TraderLlama { allow_stand_sliding, .. }
            | MobVariant::Camel { allow_stand_sliding, ..  } | MobVariant::CamelHusk { allow_stand_sliding, ..  } => {
                *allow_stand_sliding = true;
            }
            _ => return,
        }
        stand_if_possible(m);
    }
    // `setFlag` syncs the standing bit (`AbstractHorse`).
    push_flags(server, eid);
    play_jump_sound(server, eid);
}

/// `AbstractHorse.handleStopJump` (`AbstractHorse`):
/// a no-op.
pub fn handle_stop_jump(_server: &mut beichen_state::ServerState, _eid: i32) {}

/// The pending rider-jump scale query for tests
/// (`AbstractHorse.playerJumpPendingScale`).
pub fn horse_jump_pending(server: &beichen_state::ServerState, eid: i32) -> f32 {
    match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Horse { jump_pending, .. }
            | MobVariant::Donkey { jump_pending, .. }
            | MobVariant::Mule { jump_pending, .. }
            | MobVariant::SkeletonHorse { jump_pending, .. }
            | MobVariant::ZombieHorse { jump_pending, .. }
            | MobVariant::Llama { jump_pending, .. }
            | MobVariant::TraderLlama { jump_pending, .. }
            | MobVariant::Camel { jump_pending, ..  } | MobVariant::CamelHusk { jump_pending, ..  }) => *jump_pending,
        _ => 0.0,
    }
}

fn set_jump_pending(server: &mut beichen_state::ServerState, eid: i32, value: f32) {
    if let Some(m) = interact::mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Horse { jump_pending, .. }
            | MobVariant::Donkey { jump_pending, .. }
            | MobVariant::Mule { jump_pending, .. }
            | MobVariant::SkeletonHorse { jump_pending, .. }
            | MobVariant::ZombieHorse { jump_pending, .. }
            | MobVariant::Llama { jump_pending, .. }
            | MobVariant::TraderLlama { jump_pending, .. }
            | MobVariant::Camel { jump_pending, ..  } | MobVariant::CamelHusk { jump_pending, ..  } => *jump_pending = value,
            _ => {}
        }
    }
}

/// `AbstractHorse.getInventoryColumns` / `AbstractNautilus.getInventoryColumns` (the column
/// count `ClientboundMountScreenOpenPacket` carries): `AbstractChestedHorse` 5 when chested,
/// `Llama` `strength` when chested, else 0. A nautilus has none (`AbstractNautilus`).
pub fn mount_inventory_columns(server: &beichen_state::ServerState, eid: i32) -> i32 {
    match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Donkey { chested, .. } | MobVariant::Mule { chested, .. }) => {
            if *chested { 5 } else { 0 }
        }
        Some(MobVariant::Llama { chested, strength, .. }
            | MobVariant::TraderLlama { chested, strength, .. }) => {
            if *chested { *strength } else { 0 }
        }
        _ => 0,
    }
}

/// The mount inventory's storage-slot count for a live
/// horse-family mob: `AbstractMountInventoryMenu.getInventorySize`
/// = `columns * 3` (`AbstractMountInventoryMenu`).
pub fn mount_inventory_size(server: &beichen_state::ServerState, eid: i32) -> usize {
    (mount_inventory_columns(server, eid).max(0) as usize) * 3
}

/// The mount inventory's storage slots (the `MobData.items`
/// slice for chested mobs; `Horse` has no storage).
pub fn mount_inventory_items<'a>(
    server: &'a beichen_state::ServerState,
    eid: i32,
) -> Option<&'a [mc_protocol::item::ItemStack]> {
    match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Donkey { items, .. } | MobVariant::Mule { items, .. }
            | MobVariant::Llama { items, .. } | MobVariant::TraderLlama { items, .. }) => {
            Some(items)
        }
        _ => None,
    }
}

/// Mutably borrow the mount inventory's storage slots.
pub fn mount_inventory_items_mut<'a>(
    server: &'a mut beichen_state::ServerState,
    eid: i32,
) -> Option<&'a mut Vec<mc_protocol::item::ItemStack>> {
    match interact::mob_mut(server, eid).map(|m| &mut m.variant) {
        Some(MobVariant::Donkey { items, .. } | MobVariant::Mule { items, .. }
            | MobVariant::Llama { items, .. } | MobVariant::TraderLlama { items, .. }) => {
            Some(items)
        }
        _ => None,
    }
}

/// `Llama.spit(target)` (`Llama`): the `LlamaSpit` spawns at
/// `x - (bbWidth + 1) / 2 * sin(yBodyRot°)`, `eyeY - 0.1`,
/// `z + (bbWidth + 1) / 2 * cos(yBodyRot°)`, then
/// `Projectile.spawnProjectileUsingShoot(spit, level, EMPTY, xd, yd + yo,
/// zd, 1.5F, this.rangedAttackUncertainty(serverLevel))` with
/// `yo = sqrt(xd² + zd²) * 0.2`, `yd = target.getY(0.333) - spit.getY()`
/// (`Llama`, 26.3 — the uncertainty is 10.0 via
/// `Llama`).
pub fn spit_at(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    let Some((level, mouth)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let (w, h) = mob.dims();
        // `this.getBbWidth()` — the llama's 0.9 box.
        // `(getBbWidth() + 1.0F) * 0.5` in float, then double (`LlamaSpit`).
        let wide = f64::from(w + 1.0) * 0.5;
        // `Mth.sin/cos(owner.yBodyRot * 0.017453292F)` (`LlamaSpit`): float product, sine table.
        let body_rad = mob.ai.state.y_body_rot * 0.017_453_292_f32;
        let (sin, cos) = (mc_rules::mth::sin(f64::from(body_rad)), mc_rules::mth::cos(f64::from(body_rad)));
        let mouth = Vec3::new(
            e.pos.x - wide * f64::from(sin),
            // `getEyeY() - 0.1` (`EntityDimensions.eyeHeight` = 1.6 for the
            // llama's 1.87 box; the port's ranged mobs use the same 0.85
            // factor off the box height).
            e.pos.y - h as f64 / 2.0 + h as f64 * 0.85 - 0.1,
            e.pos.z + wide * f64::from(cos),
        );
        Some((e.level, mouth))
    }) else {
        return;
    };
    // `target.getY(0.3333333333333333)` — the feet plus a third of the box.
    let Some((tx, ty, tz)) = target_y(server, target, 0.3333333333333333) else {
        return;
    };
    let xd = tx - mouth.x;
    let yd = ty - mouth.y;
    let zd = tz - mouth.z;
    let yo = (xd * xd + zd * zd).sqrt() * 0.20000000298023224;
    // `this.rangedAttackUncertainty(serverLevel)` (`Llama`, 26.3:
    // a constant 10.0, replacing the inlined literal).
    let uncertainty = crate::mobs::ranged_attack_uncertainty(
        server,
        if server
            .entity_of(eid)
            .is_some_and(|e| e.kind.type_name() == "minecraft:trader_llama")
        {
            "minecraft:trader_llama"
        } else {
            "minecraft:llama"
        },
    );
    // The spit's own `Entity.random` stream carries the launch spread
    // (`Projectile.getMovementToShoot`, `Projectile`); the
    // spawned spit continues that stream (`spawn_entity_built`).
    crate::entities::spawn_entity_built(server, level, Some(eid), mouth, |rng| {
        let vel = crate::mobs::shoot_direction(
            xd,
            yd + yo,
            zd,
            1.5,
            uncertainty,
            rng,
        );
        let (yaw, pitch) = crate::mobs::velocity_rotations(vel);
        (EntData::LlamaSpit { owner: Some(eid), life: 0 }, vel, yaw, pitch)
    });
    // `this.didSpit = true` (`Llama`) — read (and cleared) by
    // `LlamaHurtByTargetGoal.canContinueToUse`, which the AI reads off the
    // `PathMob` mirror of the flag.
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.state.did_spit = true;
        }
    }
    // `level.playSound(null, getX(), getY(), getZ(), SoundEvents.LLAMA_SPIT,
    // NEUTRAL, 1.0F, 1.0F + (random.nextFloat() - random.nextFloat()) * 0.2F)`
    // (`Llama`) — the llama's own `Entity.random` stream.
    let pitch = server
        .entity_random(eid)
        .map(|rng| 1.0 + (rng.next_f32() - rng.next_f32()) * 0.2)
        .unwrap_or(1.0);
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.llama.spit",
        mouth,
        SoundSource::Neutral,
        1.0,
        pitch,
    );
}

/// `target.getY(fraction)` for a player or a stored mob (the feet plus
/// `fraction * the box height`).
fn target_y(server: &beichen_state::ServerState, target: i32, fraction: f64) -> Option<(f64, f64, f64)> {
    if let Some(p) = server.players().players.get(&target) {
        if p.dead {
            return None;
        }
        return Some((p.pos.x, p.pos.y + 1.8 * fraction, p.pos.z));
    }
    let e = server.entity_of(target)?;
    let (_, h) = e.kind.dims();
    let feet = e.feet_pos();
    Some((feet.x, feet.y + h as f64 * fraction, feet.z))
}
