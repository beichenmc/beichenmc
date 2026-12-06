//! Fox runtime (`Fox`): the goal view the server answers for each brain tick, and the flag writes the goals
//! emit back (`AiAction::FoxSetFlag`, `FoxClearStates`).
//!
//! `alertable` is `FoxBehaviorGoal.alertable` (`Fox`): a `LivingEntity` within 12 blocks of the fox
//! (`TargetingConditions.forCombat().range(12).ignoreLineOfSight()`, `TargetingConditions`) that the
//! fox's `FoxAlertableEntitiesSelector` (`Fox`) accepts.

use beichen_player::entity::living::{fox_flags_byte, MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_player::pose;
use mc_ai::goals::fox::flag;
use mc_ai::goals::{NearestAttackableTargetGoal, TargetKind};
use mc_ai::world::{EntityRef, FoxView};
use mc_data::math::{BlockPos, Vec3};

use crate::raids;
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `TargetingConditions.forCombat().range(12.0)` (`Fox`).
const ALERT_RANGE: f64 = 12.0;

/// The fox's view for this brain tick, or `None` for every other mob.
pub fn view(server: &mut beichen_state::ServerState, eid: i32) -> Option<FoxView> {
    let (level, feet, state, defending, trusted_raw) = {
        let e = server.entity_of(eid)?;
        let EntData::Mob(m) = &e.data else { return None };
        let MobVariant::Fox { sitting, sleeping, crouching, interested, faceplanted, crouch_amount, pouncing, defending, trusted, .. } =
            m.variant
        else {
            return None;
        };
        (
            e.level,
            e.feet_pos(),
            (sitting, crouching, interested, sleeping, faceplanted, e.is_in_powder_snow, pouncing, crouch_amount >= 5.0),
            defending,
            trusted,
        )
    };
    let (sitting, crouching, interested, sleeping, faceplanted, in_powder_snow, pouncing, fully_crouched) = state;
    let block = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    // `DATA_TRUSTED_ID_0/1` as `EntityReference.getEntity(level, LivingEntity.class)` sees it: the uuid is kept, and
    // the entity id is set when that player is online in this level.
    let trusted = trusted_raw.map(|slot| {
        slot.map(|uuid| {
            let eid = server.players().players.values().find(|p| p.level == level && p.identity.uuid == uuid).map(|p| p.eid);
            (uuid.as_u128(), eid)
        })
    });
    Some(FoxView {
        sitting,
        crouching,
        interested,
        sleeping,
        faceplanted,
        alertable: alertable(server, eid, feet, &trusted),
        in_village: raids::is_village(server, level, block),
        is_thundering: server.core().weather_thunder,
        in_powder_snow,
        pouncing,
        fully_crouched,
        item_pos: nearest_item(server, level, feet),
        defending,
        trusted,
    })
}

/// `FoxSearchForItemsGoal`'s `getEntitiesOfClass(ItemEntity.class, box.inflate(8, 8, 8), ALLOWED_ITEMS)` (`Fox`),
/// with `ALLOWED_ITEMS` = no pick-up delay and alive. The first match in entity order, as `items.get(0)`.
fn nearest_item(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, feet: Vec3) -> Option<Vec3> {
    server.level(level).entities.iter().find_map(|e| {
        if e.removed {
            return None;
        }
        let EntData::Item { pickup_delay, .. } = &e.data else { return None };
        let p = e.feet_pos();
        let inside = (p.x - feet.x).abs() <= 8.0 && (p.y - feet.y).abs() <= 8.0 && (p.z - feet.z).abs() <= 8.0;
        (*pickup_delay <= 0 && inside).then_some(p)
    })
}

/// `FoxBehaviorGoal.alertable` (`Fox`): the living entities within the fox's search box and range that
/// `FoxAlertableEntitiesSelector` (`Fox`) accepts. A trusted player is never alertable (`Fox.trusts`,
/// `Fox`).
fn alertable(server: &beichen_state::ServerState, fox: i32, feet: Vec3, trusted: &[Option<(u128, Option<i32>)>; 2]) -> bool {
    let Some(level) = server.entity_of(fox).map(|e| e.level) else { return false };
    // `getNearbyEntities(…, box.inflate(12, 6, 12))` then `forCombat`'s range: the squared distance from the fox to
    // the target's feet within 12 blocks (`TargetingConditions`, `targeter.distanceToSqr`).
    let in_reach = |x: f64, y: f64, z: f64| {
        let (dx, dy, dz) = (x - feet.x, y - feet.y, z - feet.z);
        dx.abs() <= ALERT_RANGE
            && dy.abs() <= 6.0
            && dz.abs() <= ALERT_RANGE
            && dx * dx + dy * dy + dz * dz <= ALERT_RANGE * ALERT_RANGE
    };
    for p in server.players().players.values() {
        if p.level != level || p.dead || !in_reach(p.pos.x, p.pos.y, p.pos.z) {
            continue;
        }
        // Players: creative and spectator never; otherwise not sneaking and not asleep in a bed.
        if p.gamemode == beichen_player::GAMEMODE_CREATIVE || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        if trusted.iter().flatten().any(|(uuid, _)| *uuid == p.identity.uuid.as_u128()) {
            continue;
        }
        if p.pose != pose::CROUCHING && p.sleeping_pos.is_none() {
            return true;
        }
    }
    for e in server.level(level).entities.iter() {
        if e.removed || e.eid == fox {
            continue;
        }
        let f = e.feet_pos();
        if !in_reach(f.x, f.y, f.z) {
            continue;
        }
        match &e.data {
            // `Fox` is never alertable (`Fox`).
            EntData::Mob(m) if m.type_name() == "minecraft:fox" => continue,
            EntData::Mob(m) if m.living.dead || m.living.health <= 0.0 => continue,
            EntData::Mob(m) => {
                let name = m.type_name();
                // Chicken, Rabbit and every `Monster` (`Fox`).
                if matches!(name, "minecraft:chicken" | "minecraft:rabbit") || mc_data::entity::is_monster(name) {
                    return true;
                }
                // `TamableAnimal` → `!isTame()` (`Fox`).
                if let Some(tame) = tamable_tame(&m.variant) {
                    if !tame {
                        return true;
                    }
                    continue;
                }
                // Anything else alive is alertable: mobs are never asleep in a bed or sneaking here.
                return true;
            }
            // An armour stand is a `LivingEntity` the selector accepts.
            EntData::ArmorStand { .. } => return true,
            _ => {}
        }
    }
    false
}

/// `TamableAnimal.isTame()` for the tamable types whose variant carries the flag; `None` for the rest.
fn tamable_tame(variant: &MobVariant) -> Option<bool> {
    match variant {
        MobVariant::Wolf { tame, .. } => Some(*tame),
        MobVariant::Cat { tame, .. } => Some(*tame),
        MobVariant::Parrot { tame, .. } => Some(*tame),
        _ => None,
    }
}

/// `Fox.setFlag(flag, value)` (`Fox`): every bit of `DATA_FLAGS_ID` is a variant field now.
pub fn set_flag(server: &mut beichen_state::ServerState, eid: i32, bit: i32, value: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(m) = &mut e.data else { return };
    let MobVariant::Fox { sitting, sleeping, crouching, interested, faceplanted, pouncing, defending, .. } =
        &mut m.variant
    else {
        return;
    };
    let before = fox_flags_byte(*sitting, *crouching, *interested, *pouncing, *sleeping, *faceplanted, *defending);
    match bit {
        flag::SITTING => *sitting = value,
        flag::CROUCHING => *crouching = value,
        flag::INTERESTED => *interested = value,
        flag::POUNCING => *pouncing = value,
        flag::SLEEPING => *sleeping = value,
        flag::FACEPLANTED => *faceplanted = value,
        flag::DEFENDING => *defending = value,
        _ => {}
    }
    let after = fox_flags_byte(*sitting, *crouching, *interested, *pouncing, *sleeping, *faceplanted, *defending);
    // `Fox.setFlag` → `entityData.set(DATA_FLAGS_ID, …)`: the synched byte is sent only when it changes.
    if before != after {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            19,
            mc_protocol::metadata::EntityDataValue::Byte(after),
        ));
    }
 }

/// `Fox.clearStates()` (`Fox`).
pub fn clear_states(server: &mut beichen_state::ServerState, eid: i32) {
    for bit in [flag::INTERESTED, flag::CROUCHING, flag::SITTING, flag::SLEEPING, flag::FACEPLANTED] {
        set_flag(server, eid, bit, false);
    }
}

/// `Fox.tick` (`Fox`): `wakeUp()` when the fox is in water, has a target, or the level is thundering
/// (`wakeUp` clears only the sleeping flag, `Fox`); `setSitting(false)` in water or asleep; and the crouch
/// ramp: `crouchAmount` grows 0.2 a tick to 5 while crouching, else it is 0.
pub fn tick_wake(server: &mut beichen_state::ServerState, eid: i32) {
    let thundering = server.core().weather_thunder;
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(m) = &mut e.data else { return };
    let (in_water, target) = (m.ai.state.in_water, m.ai.state.target.is_some());
    let MobVariant::Fox { sitting, sleeping, crouching, crouch_amount, interested, faceplanted, pouncing, defending, .. } =
        &mut m.variant
    else {
        return;
    };
    let before = fox_flags_byte(*sitting, *crouching, *interested, *pouncing, *sleeping, *faceplanted, *defending);
    if in_water || target || thundering {
        *sleeping = false;
    }
    if in_water || *sleeping {
        *sitting = false;
    }
    if *crouching {
        *crouch_amount = (*crouch_amount + 0.2).min(5.0);
    } else {
        *crouch_amount = 0.0;
    }
    let after = fox_flags_byte(*sitting, *crouching, *interested, *pouncing, *sleeping, *faceplanted, *defending);
    if before != after {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            19,
            mc_protocol::metadata::EntityDataValue::Byte(after),
        ));
    }
 }

/// `Fox.aiStep`'s mouth block (`Fox`, the `isEffectiveAi` branch): `ticksSinceEaten` grows every tick. A fox
/// that `canEat` (`Fox`: consumable food in the main hand, no target, on the ground, awake) finishes the food
/// past 600 ticks, using up one item and resetting the counter. Past 560 it rolls the eating sound at 10% a tick
/// (`nextFloat() < 0.1F`, drawn only past 560); the sound plays at pitch 1.0 (`Fox.playEatingSound`).
pub fn tick_eat(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let (feet, on_ground) = (e.feet_pos(), e.on_ground);
    let EntData::Mob(m) = &mut e.data else { return };
    if m.no_ai || m.living.dead {
        return;
    }
    let mouth_food = {
        let mouth = &m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
        !mouth.is_empty() && is_consumable_food(mouth)
    };
    let no_target = m.ai.state.target.is_none();
    let MobVariant::Fox { sleeping, ticks_since_eaten, .. } = &mut m.variant else { return };
    *ticks_since_eaten += 1;
    let ticks = *ticks_since_eaten;
    let can_eat = mouth_food && no_target && on_ground && !*sleeping;
    if !can_eat {
        return;
    }
    let mut eating_sound_roll = false;
    if ticks > 600 {
        *ticks_since_eaten = 0;
        let mouth = &mut m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
        // `finishUsingItem`: one item is used up; berries leave no remainder.
        mouth.count -= 1;
        if mouth.count <= 0 {
            *mouth = beichen_player::entity::living::empty_stack();
        }
    } else if ticks > 560 {
        eating_sound_roll = true;
    }
    if eating_sound_roll {
        let Some(rng) = server.entity_random(eid) else { return };
        if rng.next_f32() < 0.1 {
            // `Fox.playEatingSound` (`Fox`): `FOX_EAT` at pitch 1.0, from the fox, source NEUTRAL.
            crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.fox.eat", feet, SoundSource::Neutral, 1.0, 1.0);
        }
    }
}

/// `Fox.isConsumableFood` (`Fox`): the item has `FOOD` and `CONSUMABLE`, read from the item record's
/// default component map.
fn is_consumable_food(stack: &mc_protocol::item::ItemStack) -> bool {
    stack.item.components_snbt().is_some_and(|c| c.contains("minecraft:food") && c.contains("minecraft:consumable"))
}

/// `Fox.canHoldItem` (`Fox`): the main hand is empty, or the fox's eating timer has started (`ticksSinceEaten
/// > 0`) and it is offered food while not holding any.
pub fn can_hold_item(mob: &MobData, stack: &mc_protocol::item::ItemStack) -> bool {
    let held = &mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
    if held.is_empty() {
        return true;
    }
    let ticks = match &mob.variant {
        MobVariant::Fox { ticks_since_eaten, .. } => *ticks_since_eaten,
        _ => 0,
    };
    ticks > 0 && is_consumable_food(stack) && !is_consumable_food(held)
}

/// `Fox.wantsToPickUp` (`Mob`) = `canHoldItem`.
pub fn wants_to_pick_up(mob: &MobData, stack: &mc_protocol::item::ItemStack) -> bool {
    can_hold_item(mob, stack)
}

/// `Fox.pickUpItem` (`Fox`): the remainder of a multi-item stack drops at the fox; the item already in the
/// mouth is spat out in front of it (`spitOutItem`, `Fox`: the item at feet + 1 with a 40-tick pickup delay,
/// `FOX_SPIT` at 1.0/1.0); the mouth takes one item; the entity is removed and `ticksSinceEaten` restarts at 0.
/// Approximation: the spat item's thrower (a `Fox` advancement credit) is not recorded, and the constructor's random
/// horizontal throw velocity is replaced by a straight up-toss of 0.2.
pub fn pick_up_item(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32) {
    let Some(stack) = server.entity_of(item_eid).and_then(|e| match &e.data {
        EntData::Item { stack, .. } => Some(stack.clone()),
        _ => None,
    }) else {
        return;
    };
    if stack.is_empty() {
        return;
    }
    let (level, feet, look, held, ok) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if !can_hold_item(mob, &stack) {
            return;
        }
        // `Entity.getLookAngle()` = `calculateViewVector(xRot, yRot)` (`Entity`; `Fox`).
        let look = mc_rules::projectile::calculate_view_vector(e.x_rot, e.y_rot);
        (
            e.level,
            e.feet_pos(),
            look,
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone(),
            true,
        )
    };
    if !ok {
        return;
    }
    if !beichen_gameplay_world::entity_events::pickup_allowed(server, eid, item_eid) {
        return;
    }
    // `dropItemStack(split(count - 1))` (`Fox`).
    let mut mouth_one = stack.clone();
    mouth_one.count = 1;
    if stack.count > 1 {
        let mut rest = stack.clone();
        rest.count = stack.count - 1;
        // `Fox.dropItemStack` (`Fox`): `new ItemEntity(level, getX(), getY(), getZ(), stack)`, a bare
        // constructor (its own velocity roll, pickup delay 0), at the feet.
        if beichen_gameplay_world::entity_events::allowed(server,
            beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &rest })
        {
            crate::entities::spawn_item_ctor(server, level, feet, 0, rest);
        }
    }
    // `spitOutItem(held)` (`Fox`): `new ItemEntity(level, getX() + lookAngle.x, getY() + 1.0,
    // getZ() + lookAngle.z, stack)` with `setPickUpDelay(40)` and the constructor's velocity.
    if !held.is_empty() && beichen_gameplay_world::entity_events::allowed(server,
        beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &held })
    {
        let spit_pos = Vec3::new(feet.x + look.x, feet.y + 1.0, feet.z + look.z);
        crate::entities::spawn_item_ctor(server, level, spit_pos, 40, held);
        crate::mobs::interact::play_mob_sound(server, eid, "minecraft:entity.fox.spit", 1.0, 1.0);
    }
    let thrower = beichen_gameplay_world::advancements::item_thrower(server, item_eid);
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = mouth_one.clone();
        mob.living.drop_chances[beichen_player::entity::living::SLOT_MAINHAND] = 2.0;
        if let MobVariant::Fox { ticks_since_eaten, .. } = &mut mob.variant {
            *ticks_since_eaten = 0;
        }
    }
    beichen_gameplay_world::advancements::item_picked_up(server, eid, &mouth_one, thrower);
    crate::entities::remove_entity_with_cause(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
    crate::mobs::broadcast_mob_equipment(server, eid);
}

/// `Fox.FoxEatBerriesGoal.pickSweetBerries` (`Fox`): the bush's age drops to 1. The count is
/// `1 + nextInt(2)`, plus one at age 3; one berry goes into the empty main hand (`setItemSlot`, which posts
/// `UNEQUIP` since berries are not equippable, `LivingEntity.onEquipItem`), the rest drop at the bush. The
/// `popResource` scatter is not modelled: the drops land at the block centre.
pub fn pick_sweet_berries(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    use beichen_world::game_event::{GameEvent, GameEventCtx};
    use beichen_world::LevelAccess as _;
    let Some((level, feet)) = server.entity_of(eid).map(|e| (e.level, e.feet_pos())) else { return };
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:sweet_berry_bush" {
        return;
    }
    let age = state.property("age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    let mut rng = server.game_rng();
    let mut count = 1 + rng.next_int(2) + if age == 3 { 1 } else { 0 };
    let berry = |n: i32| mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:sweet_berries").unwrap_or(mc_data::item::Item::AIR),
        count: n,
        patch: Default::default(),
    };
    let hand_empty = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty(),
        _ => return,
    };
    if hand_empty {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(m) = &mut e.data {
                m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = berry(1);
                m.living.drop_chances[beichen_player::entity::living::SLOT_MAINHAND] = 2.0;
            }
        }
        server.level_ctx(level).game_event(GameEvent::UNEQUIP, feet, GameEventCtx::of_source(Some(eid)));
        count -= 1;
    }
    if count > 0 {
        crate::entities::spawn_item_entity(
            server,
            level,
            Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            berry(count),
        );
    }
    crate::entities::broadcast_sound(server, level, "minecraft:block.sweet_berry_bush.pick_berries", feet, SoundSource::Neutral, 1.0, 1.0);
    let new = beichen_world::blocks::set(state, "age", "1");
    server.set_block(level, pos, new, 2);
    server.level_ctx(level).game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of(Some(eid), Some(new)));
}

/// `Fox.FoxEatBerriesGoal.pickGlowBerry` → `CaveVines.use` (`Fox`): the cave vine's glow berries, with
/// the fox as the source and no tool.
pub fn pick_glow_berry(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    let state = server.level(level).world.block_state(pos);
    if state.property("berries") != Some("true") {
        return;
    }
    beichen_gameplay_world::blocks::cave_vines_pick(server, level, eid, pos, state);
}

/// `Fox.Variant.byBiome` (`Fox`): the snow fox (1) in the `spawns_snow_foxes` biomes, the red fox (0) elsewhere.
pub fn variant_for_biome(biome: &str) -> i32 {
    match mc_data::synced::biome_id(biome) {
        Some(id) if mc_data::tags::contains("minecraft:worldgen/biome", "minecraft:spawns_snow_foxes", id) => 1,
        _ => 0,
    }
}

/// `Fox.finalizeSpawn`'s variant (`Fox`) for a fox at `feet`, set before the goal set is registered so
/// `setTargetGoals` (`Fox`) builds that variant's prey goals.
pub fn apply_biome_variant(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, feet: Vec3, mob: &mut MobData) {
    let block = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
    let biome = crate::spawning::biome_name_at(server, level, block);
    if let MobVariant::Fox { kind, .. } = &mut mob.variant {
        *kind = variant_for_biome(biome);
    }
}

/// `Fox.setTargetGoals` (`Fox`), run at spawn: the red fox (variant 0) hunts land prey at priority 4,
/// turtle eggs at 4 and fish at 6; the snow fox (variant 1) hunts fish at 4, land prey and turtle eggs at 6.
/// Each is a `NearestAttackableTargetGoal` (`Fox`): land prey (`Animal`, chickens and rabbits)
/// every 10 ticks, baby turtles (`Turtle.BABY_ON_LAND_SELECTOR`, approximated by `age < 0`, as the zombie
/// selector does) every 10, schooling fish (`AbstractFish`, cod, salmon and tropical fish) every 20.
pub fn register_prey_targets(mob: &mut MobData) {
    let kind = match mob.variant {
        MobVariant::Fox { kind, .. } => kind,
        _ => return,
    };
    let (land, turtle, fish) = if kind == 0 { (4, 4, 6) } else { (6, 6, 4) };
    let targets = &mut mob.ai.targets;
    targets.add_goal(
        land,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Any, 10, false, false)
                .with_selector(land_prey),
        ),
    );
    targets.add_goal(
        turtle,
        Box::new(
            NearestAttackableTargetGoal::with_interval(
                TargetKind::TypeId(type_id("minecraft:turtle")),
                10,
                false,
                false,
            )
            .with_selector(baby_turtle),
        ),
    );
    targets.add_goal(
        fish,
        Box::new(
            NearestAttackableTargetGoal::with_interval(TargetKind::Any, 20, false, false)
                .with_selector(schooling_fish),
        ),
    );
}

/// `Fox.LAND_PREY`: `target instanceof Chicken || target instanceof Rabbit` (`Fox`).
fn land_prey(e: &EntityRef) -> bool {
    matches!(e.type_name, "minecraft:chicken" | "minecraft:rabbit")
}

/// `Turtle.BABY_ON_LAND_SELECTOR` (`Fox`), with the water half approximated by `age < 0`.
fn baby_turtle(e: &EntityRef) -> bool {
    e.age < 0
}

/// `target instanceof AbstractSchoolingFish` (`Fox`).
fn schooling_fish(e: &EntityRef) -> bool {
    matches!(e.type_name, "minecraft:cod" | "minecraft:salmon" | "minecraft:tropical_fish")
}

fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `Fox.breed` (`Fox`): the offspring trusts the animal's love cause, then the partner's when that is a
/// different player (`addTrustedEntity`, `Fox`).
pub fn add_breeding_trust(server: &mut beichen_state::ServerState, child: i32, animal: Option<uuid::Uuid>, partner: Option<uuid::Uuid>) {
    let partner = partner.filter(|p| Some(*p) != animal);
    let Some(e) = server.entity_of_mut(child) else { return };
    let EntData::Mob(m) = &mut e.data else { return };
    let MobVariant::Fox { trusted, .. } = &mut m.variant else { return };
    for cause in [animal, partner].into_iter().flatten() {
        beichen_player::entity::living::fox_add_trusted(trusted, cause);
    }
}

/// `Fox.onOffspringSpawnedFromEgg` (`Fox`): `((Fox)offspring).addTrustedEntity(spawner)`, the player who
/// used the spawn egg.
pub fn trust_spawner(server: &mut beichen_state::ServerState, child: i32, spawner: uuid::Uuid) {
    let Some(e) = server.entity_of_mut(child) else { return };
    let EntData::Mob(m) = &mut e.data else { return };
    let MobVariant::Fox { trusted, .. } = &mut m.variant else { return };
    beichen_player::entity::living::fox_add_trusted(trusted, spawner);
}
