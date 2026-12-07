//! Concrete brain sensors — vanilla `sensing**`
//! (the ones the ported brain mobs register).
//!
//! Every sensor writes memory ids into [`Brain`]; the memory values are
//! entity-id lists (the [`crate::brain::NearestVisibleLivingEntities`] port
//! keeps the scan-time sorted id list; consumers re-resolve through
//! [`crate::world::MobWorld::entity_ref`]).

use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_data::tags;

use crate::brain::{
    is_entity_attackable, is_entity_targetable, Brain, MemoryModuleType, MemoryValue,
    NearestVisibleLivingEntities, Sensor,
};
use crate::random::RandomSource;
use crate::world::{EntityRef, MobWorld, PathMob};

/// Sorted-by-distance scan shared by the sensors.
fn in_range_sorted(world: &dyn MobWorld, mob: &PathMob, dx: f64, dy: f64, dz: f64) -> Vec<EntityRef> {
    let mut list = world.entities_in_box(mob.pos, dx, dy, dz);
    list.retain(|e| e.id != mob.eid && e.is_alive);
    list.sort_by(|a, b| {
        let da = mob.distance_to_sqr_ref(a);
        let db = mob.distance_to_sqr_ref(b);
        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
    });
    list
}

fn set_id_list(brain: &mut Brain, ty: MemoryModuleType, list: &[EntityRef]) {
    brain.set(ty, MemoryValue::EntityList(list.iter().map(|e| e.id).collect()));
}

/// `NearestLivingEntitySensor` — `NearestLivingEntitySensor`.
pub struct NearestLivingEntitySensor;

impl Sensor for NearestLivingEntitySensor {
    fn paper_sensor_name(&self) -> Option<&'static str> {
        Some("nearestlivingentitysensor")
    }

    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let r = mob.follow_range;
        let list = in_range_sorted(world, mob, r, r, r);
        set_id_list(brain, MemoryModuleType::NearestLivingEntities, &list);
        let visible: Vec<i32> = list
            .iter()
            .filter(|e| is_entity_targetable(world, brain, mob, e))
            .map(|e| e.id)
            .collect();
        brain.set(
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryValue::NearestVisible(NearestVisibleLivingEntities { ids: visible }),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestLivingEntities,
            MemoryModuleType::NearestVisibleLivingEntities,
        ]
    }
}

/// `Warden.canTargetEntity` (`Warden`) over [`EntityRef`]: alive,
/// not creative/spectator, not allied, and neither an armor stand nor another
/// warden. Vanilla also checks `isInvulnerable` and the world border — neither
/// is on [`EntityRef`] (documented; the host-side filter in `gameplay::mobs
/// ::warden` runs the exact predicate for the anger table).
fn warden_can_target(e: &EntityRef) -> bool {
    e.is_alive
        && !e.is_spectator
        && !e.is_creative
        && !e.is_allied
        && e.type_name != "minecraft:armor_stand"
        && e.type_name != "minecraft:warden"
}

/// `WardenEntitySensor` — `WardenEntitySensor` (over
/// `NearestLivingEntitySensor`): `NEAREST_ATTACKABLE` = the closest
/// targetable player, else the closest targetable non-player
/// (`getClosest`).
pub struct WardenEntitySensor;

impl Sensor for WardenEntitySensor {
    fn do_tick(
        &mut self,
        brain: &mut Brain,
        mob: &PathMob,
        world: &dyn MobWorld,
        rng: &mut dyn RandomSource,
    ) {
        NearestLivingEntitySensor.do_tick(brain, mob, world, rng);
        let ids = match brain.get(MemoryModuleType::NearestLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => ids.clone(),
            _ => Vec::new(),
        };
        let mut closest: Option<i32> = None;
        for want_player in [true, false] {
            for &id in &ids {
                let Some(e) = world.entity_ref(id) else { continue };
                if warden_can_target(&e) && e.is_player == want_player {
                    closest = Some(id);
                    break;
                }
            }
            if closest.is_some() {
                break;
            }
        }
        match closest {
            Some(id) => brain.set(MemoryModuleType::NearestAttackable, MemoryValue::Entity(id)),
            // `ifPresentOrElse`'s erase branch.
            None => brain.erase(MemoryModuleType::NearestAttackable),
        }
    }

    fn requires(&self) -> &[MemoryModuleType] {
        // `Iterables.concat(super.requires(), List.of(NEAREST_ATTACKABLE))`
        // .
        &[
            MemoryModuleType::NearestLivingEntities,
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::NearestAttackable,
        ]
    }
}

/// `PlayerSensor` — `PlayerSensor`.
pub struct PlayerSensor;

impl Sensor for PlayerSensor {
    fn paper_sensor_name(&self) -> Option<&'static str> {
        Some("playersensor")
    }

    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let r = mob.follow_range;
        let players: Vec<EntityRef> = in_range_sorted(world, mob, r, r, r)
            .into_iter()
            .filter(|e| e.is_player && !e.is_spectator)
            .collect();
        set_id_list(brain, MemoryModuleType::NearestPlayers, &players);
        let visible: Vec<EntityRef> = players
            .iter()
            .filter(|e| is_entity_targetable(world, brain, mob, e))
            .copied()
            .collect();
        brain.set_or_erase(
            MemoryModuleType::NearestVisiblePlayer,
            visible.first().map(|e| MemoryValue::Entity(e.id)),
        );
        let attackable: Vec<EntityRef> = visible
            .iter()
            .filter(|e| is_entity_attackable(world, brain, mob, e))
            .copied()
            .collect();
        set_id_list(brain, MemoryModuleType::NearestVisibleAttackablePlayers, &attackable);
        brain.set_or_erase(
            MemoryModuleType::NearestVisibleAttackablePlayer,
            attackable.first().map(|e| MemoryValue::Entity(e.id)),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestPlayers,
            MemoryModuleType::NearestVisiblePlayer,
            MemoryModuleType::NearestVisibleAttackablePlayer,
            MemoryModuleType::NearestVisibleAttackablePlayers,
        ]
    }
}

/// `HurtBySensor` — `HurtBySensor`.
///
/// The port has no `DamageSource` memory; `PathMob.last_hurt_by_mob`
/// (synced from the live `LivingEntity.lastHurtByMob` every tick) is the
/// source of truth for `HURT_BY_ENTITY`, and `HURT_BY` is a presence flag.
pub struct HurtBySensor;

impl Sensor for HurtBySensor {
    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        // `HurtBySensor.doTick` (`HurtBySensor`): `HURT_BY` while
        // `getLastDamageSource()` is set, which drops 40 ticks after the hit
        // (`LivingEntity`). The source need not be a mob.
        // `last_damage_stamp` is the game time of that hit (`mobs/mod.rs`).
        if world.game_time() - mob.last_damage_stamp <= 40 {
            brain.set(MemoryModuleType::HurtBy, MemoryValue::Unit);
        } else {
            brain.erase(MemoryModuleType::HurtBy);
        }
        // `HURT_BY_ENTITY` only for a living attacker; it is not erased when the
        // source expires (`HurtBySensor`).
        let live = mob
            .last_hurt_by_mob
            .filter(|e| e.is_alive)
            .and_then(|e| world.entity_ref(e.id).filter(|l| l.is_alive));
        if let Some(e) = live {
            brain.set(MemoryModuleType::HurtByEntity, MemoryValue::Entity(e.id));
        }
        if let Some(id) = brain.get_entity(MemoryModuleType::HurtByEntity) {
            let alive = world.entity_ref(id).map(|e| e.is_alive).unwrap_or(false);
            if !alive {
                brain.erase(MemoryModuleType::HurtByEntity);
            }
        }
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[MemoryModuleType::HurtBy, MemoryModuleType::HurtByEntity]
    }
}

/// `NearestItemSensor` — `NearestItemSensor`.
///
/// `wanted` is the mob's `wantsToPickUp(level, stack)` over an item entity
/// (the port hangs the stack's item on the [`EntityRef`]).
pub type ItemWantedPredicate = fn(&Brain, &PathMob, &EntityRef) -> bool;

pub struct NearestItemSensor {
    pub wanted: ItemWantedPredicate,
}

impl NearestItemSensor {
    pub fn new(wanted: ItemWantedPredicate) -> Self {
        Self { wanted }
    }
}

impl Sensor for NearestItemSensor {
    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let items = in_range_sorted(world, mob, 32.0, 16.0, 32.0);
        let eye = mc_data::math::Vec3::new(mob.pos.x, mob.eye_y(), mob.pos.z);
        for item in &items {
            if item.type_name != "minecraft:item" {
                continue;
            }
            if !(self.wanted)(brain, mob, item) {
                continue;
            }
            if mob.distance_to_sqr_ref(item) > 32.0 * 32.0 {
                continue;
            }
            if !world.has_line_of_sight(eye, item.pos) {
                continue;
            }
            brain.set(MemoryModuleType::NearestVisibleWantedItem, MemoryValue::Entity(item.id));
            return;
        }
        brain.erase(MemoryModuleType::NearestVisibleWantedItem);
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[MemoryModuleType::NearestVisibleWantedItem]
    }
}

/// `AdultSensorAnyType` — `AdultSensorAnyType`.
pub struct AdultSensorAnyType;

impl Sensor for AdultSensorAnyType {
    fn do_tick(&mut self, brain: &mut Brain, _mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let adult = match brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned() {
            Some(MemoryValue::NearestVisible(nv)) => nv.find_closest(world, |e| {
                tags::contains("minecraft:entity_type", "followable_friendly_mobs", e.type_id)
                    && !e.is_baby
            }),
            _ => None,
        };
        brain.set_or_erase(
            MemoryModuleType::NearestVisibleAdult,
            adult.map(|e| MemoryValue::Entity(e.id)),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::NearestVisibleAdult,
        ]
    }
}

// ---- piglin / hoglin / brute specific -------------------------------------

/// `PiglinAi.isWearingSafeArmor` — `PiglinAi`: any `ARMOR` slot
/// holds a `#piglin_safe_armor` item.
pub fn is_wearing_safe_armor(e: &EntityRef) -> bool {
    e.armor
        .iter()
        .any(|item| item.0 != 0 && tags::item_contains("piglin_safe_armor", item.0))
}

/// `PiglinAi.isPlayerHoldingLovedItem` — `PiglinAi`: a player's
/// main/off hand holds a `#piglin_loved` item.
pub fn is_player_holding_loved_item(e: &EntityRef) -> bool {
    e.is_player
        && (is_loved_item(e.main_hand) || is_loved_item(e.off_hand))
}

/// `PiglinAi.isLovedItem` — `PiglinAi`.
pub fn is_loved_item(item: Item) -> bool {
    item.0 != 0 && tags::item_contains("piglin_loved", item.0)
}

/// `PiglinAi.isZombified` — `PiglinAi`.
pub fn is_zombified(e: &EntityRef) -> bool {
    e.type_name == "minecraft:zombified_piglin" || e.type_name == "minecraft:zoglin"
}

fn is_nemesis_type(e: &EntityRef) -> bool {
    e.type_name == "minecraft:wither_skeleton" || e.type_name == "minecraft:wither"
}

/// `PiglinSpecificSensor` — `PiglinSpecificSensor`.
pub struct PiglinSpecificSensor;

impl Sensor for PiglinSpecificSensor {
    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let repellent = find_nearest_repellent(world, mob.block_position(), 8, 4, true);
        brain.set_or_erase(
            MemoryModuleType::NearestRepellent,
            repellent.map(MemoryValue::BlockPos),
        );

        let mut nemesis: Option<i32> = None;
        let mut huntable_hoglin: Option<i32> = None;
        let mut baby_hoglin: Option<i32> = None;
        let mut zombified: Option<i32> = None;
        let mut player_not_wearing_gold: Option<i32> = None;
        let mut player_holding_wanted_item: Option<i32> = None;
        let mut visible_adult_hoglin_count = 0;
        let mut visible_adult_piglins: Vec<i32> = Vec::new();

        let visible = match brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned() {
            Some(MemoryValue::NearestVisible(nv)) => nv,
            _ => NearestVisibleLivingEntities::default(),
        };
        for id in &visible.ids {
            let Some(e) = world.entity_ref(*id) else { continue };
            match e.type_name {
                "minecraft:hoglin" => {
                    if e.is_baby {
                        if baby_hoglin.is_none() {
                            baby_hoglin = Some(e.id);
                        }
                    } else {
                        visible_adult_hoglin_count += 1;
                        if huntable_hoglin.is_none() && e.hoglin_can_be_hunted {
                            huntable_hoglin = Some(e.id);
                        }
                    }
                }
                "minecraft:piglin_brute" => visible_adult_piglins.push(e.id),
                "minecraft:piglin" => {
                    if e.is_baby {
                        // `babyPiglin` is tracked in vanilla but only used for
                        // the piglin-count branch below (babies don't count).
                    } else {
                        visible_adult_piglins.push(e.id);
                    }
                }
                "minecraft:player" => {
                    if player_not_wearing_gold.is_none()
                        && !is_wearing_safe_armor(&e)
                        && crate::brain::can_attack(world, &e)
                    {
                        player_not_wearing_gold = Some(e.id);
                    }
                    if player_holding_wanted_item.is_none()
                        && !e.is_spectator
                        && is_player_holding_loved_item(&e)
                    {
                        player_holding_wanted_item = Some(e.id);
                    }
                }
                _ => {
                    if nemesis.is_none() && is_nemesis_type(&e) {
                        nemesis = Some(e.id);
                    } else if zombified.is_none() && is_zombified(&e) {
                        zombified = Some(e.id);
                    }
                }
            }
        }

        // `PiglinAi.findNearbyAdultPiglins(brain)` — adult piglins from the
        // full (unfiltered) living-entity list.
        let mut nearby_adults: Vec<i32> = Vec::new();
        if let Some(MemoryValue::EntityList(ids)) = brain.get(MemoryModuleType::NearestLivingEntities).cloned() {
            for id in ids {
                if let Some(e) = world.entity_ref(id) {
                    if (e.type_name == "minecraft:piglin" || e.type_name == "minecraft:piglin_brute")
                        && !e.is_baby
                    {
                        nearby_adults.push(id);
                    }
                }
            }
        }

        brain.set_or_erase(MemoryModuleType::NearestVisibleNemesis, nemesis.map(MemoryValue::Entity));
        brain.set_or_erase(
            MemoryModuleType::NearestVisibleHuntableHoglin,
            huntable_hoglin.map(MemoryValue::Entity),
        );
        brain.set_or_erase(
            MemoryModuleType::NearestVisibleBabyHoglin,
            baby_hoglin.map(MemoryValue::Entity),
        );
        brain.set_or_erase(
            MemoryModuleType::NearestVisibleZombified,
            zombified.map(MemoryValue::Entity),
        );
        brain.set_or_erase(
            MemoryModuleType::NearestTargetablePlayerNotWearingGold,
            player_not_wearing_gold.map(MemoryValue::Entity),
        );
        brain.set_or_erase(
            MemoryModuleType::NearestPlayerHoldingWantedItem,
            player_holding_wanted_item.map(MemoryValue::Entity),
        );
        brain.set(MemoryModuleType::NearbyAdultPiglins, MemoryValue::EntityList(nearby_adults));
        brain.set(
            MemoryModuleType::NearestVisibleAdultPiglins,
            MemoryValue::EntityList(visible_adult_piglins.clone()),
        );
        brain.set(
            MemoryModuleType::VisibleAdultPiglinCount,
            MemoryValue::Int(visible_adult_piglins.len() as i32),
        );
        brain.set(
            MemoryModuleType::VisibleAdultHoglinCount,
            MemoryValue::Int(visible_adult_hoglin_count),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::NearestLivingEntities,
            MemoryModuleType::NearestVisibleNemesis,
            MemoryModuleType::NearestTargetablePlayerNotWearingGold,
            MemoryModuleType::NearestPlayerHoldingWantedItem,
            MemoryModuleType::NearestVisibleHuntableHoglin,
            MemoryModuleType::NearestVisibleBabyHoglin,
            MemoryModuleType::NearestVisibleAdultPiglins,
            MemoryModuleType::NearbyAdultPiglins,
            MemoryModuleType::VisibleAdultPiglinCount,
            MemoryModuleType::VisibleAdultHoglinCount,
            MemoryModuleType::NearestRepellent,
            MemoryModuleType::NearestVisibleZombified,
        ]
    }
}

/// `HoglinSpecificSensor` — `HoglinSpecificSensor`.
pub struct HoglinSpecificSensor;

impl Sensor for HoglinSpecificSensor {
    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let repellent = find_nearest_repellent(world, mob.block_position(), 8, 4, false);
        brain.set_or_erase(
            MemoryModuleType::NearestRepellent,
            repellent.map(MemoryValue::BlockPos),
        );

        let mut adult_piglin: Option<i32> = None;
        let mut adult_piglin_count = 0;
        let mut adult_hoglins: Vec<i32> = Vec::new();
        let visible = match brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned() {
            Some(MemoryValue::NearestVisible(nv)) => nv,
            _ => NearestVisibleLivingEntities::default(),
        };
        for id in &visible.ids {
            let Some(e) = world.entity_ref(*id) else { continue };
            if e.is_baby {
                continue;
            }
            if e.type_name == "minecraft:piglin" {
                adult_piglin_count += 1;
                if adult_piglin.is_none() {
                    adult_piglin = Some(e.id);
                }
            }
            if e.type_name == "minecraft:hoglin" {
                adult_hoglins.push(e.id);
            }
        }
        brain.set_or_erase(
            MemoryModuleType::NearestVisibleAdultPiglin,
            adult_piglin.map(MemoryValue::Entity),
        );
        brain.set(
            MemoryModuleType::NearestVisibleAdultHoglins,
            MemoryValue::EntityList(adult_hoglins.clone()),
        );
        brain.set(MemoryModuleType::VisibleAdultPiglinCount, MemoryValue::Int(adult_piglin_count));
        brain.set(
            MemoryModuleType::VisibleAdultHoglinCount,
            MemoryValue::Int(adult_hoglins.len() as i32),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::NearestRepellent,
            MemoryModuleType::NearestVisibleAdultPiglin,
            MemoryModuleType::NearestVisibleAdultHoglins,
            MemoryModuleType::VisibleAdultPiglinCount,
            MemoryModuleType::VisibleAdultHoglinCount,
        ]
    }
}

/// `PiglinBruteSpecificSensor` — `PiglinBruteSpecificSensor`.
pub struct PiglinBruteSpecificSensor;

impl Sensor for PiglinBruteSpecificSensor {
    fn do_tick(&mut self, brain: &mut Brain, _mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let nemesis = match brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned() {
            Some(MemoryValue::NearestVisible(nv)) => nv.find_closest(world, is_nemesis_type),
            _ => None,
        };
        brain.set_or_erase(MemoryModuleType::NearestVisibleNemesis, nemesis.map(|e| MemoryValue::Entity(e.id)));

        let mut adults: Vec<i32> = Vec::new();
        if let Some(MemoryValue::EntityList(ids)) = brain.get(MemoryModuleType::NearestLivingEntities).cloned() {
            for id in ids {
                if let Some(e) = world.entity_ref(id) {
                    if (e.type_name == "minecraft:piglin" || e.type_name == "minecraft:piglin_brute")
                        && !e.is_baby
                    {
                        adults.push(id);
                    }
                }
            }
        }
        brain.set(MemoryModuleType::NearbyAdultPiglins, MemoryValue::EntityList(adults));
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::NearestVisibleNemesis,
            MemoryModuleType::NearbyAdultPiglins,
            MemoryModuleType::NearestLivingEntities,
        ]
    }
}

/// `BlockPos.findClosestMatch(pos, horizontalRange, verticalRange, predicate)`
/// (`BlockPos:...`) for the repel­lent scans: the closest pos in the
/// `±h × ±v × ±h` box (ties: the first found in x→y→z order, matching the
/// vanilla iteration order closely enough for the 0/1-repellent cases here).
pub fn find_nearest_repellent(
    world: &dyn MobWorld,
    center: BlockPos,
    h: i32,
    v: i32,
    piglin: bool,
) -> Option<BlockPos> {
    let is_repellent = |pos: BlockPos| -> bool {
        let state = world.block_state(pos);
        if piglin {
            // `PiglinSpecificSensor.isValidRepellent`: the tag, with
            // soul campfires only when lit.
            if !state.is_in_tag("minecraft:piglin_repellents") {
                return false;
            }
            if state.block().name() == "minecraft:soul_campfire" {
                return state.property("lit") == Some("true");
            }
            true
        } else {
            // `HoglinSpecificSensor`: the tag alone.
            state.is_in_tag("minecraft:hoglin_repellents")
        }
    };
    if is_repellent(center) {
        return Some(center);
    }
    let mut best: Option<(BlockPos, i64)> = None;
    for dy in -v..=v {
        for dx in -h..=h {
            for dz in -h..=h {
                let pos = BlockPos::new(center.x + dx, center.y + dy, center.z + dz);
                if !is_repellent(pos) {
                    continue;
                }
                let d = (dx * dx + dy * dy + dz * dz) as i64;
                if best.map(|(_, bd)| d < bd).unwrap_or(true) {
                    best = Some((pos, d));
                }
            }
        }
    }
    best.map(|(p, _)| p)
}

// ---------------------------------------------------------------------------
// Villager sensors (`Villager` BRAIN_PROVIDER)
// ---------------------------------------------------------------------------

/// `VillagerHostilesSensor` —
/// `ACCEPTABLE_DISTANCE_FROM_HOSTILES`, the per-type "feels scared" radius.
fn villager_hostile_distance(type_name: &str) -> Option<f64> {
    Some(match type_name {
        "minecraft:drowned" => 8.0,
        "minecraft:evoker" => 12.0,
        "minecraft:husk" => 8.0,
        "minecraft:illusioner" => 12.0,
        "minecraft:pillager" => 15.0,
        "minecraft:ravager" => 12.0,
        "minecraft:vex" => 8.0,
        "minecraft:vindicator" => 10.0,
        "minecraft:zoglin" => 10.0,
        "minecraft:zombie" => 8.0,
        "minecraft:zombie_villager" => 8.0,
        _ => return None,
    })
}

/// `VillagerHostilesSensor` (`VillagerHostilesSensor`) — scan rate
/// 20 (`NearestVisibleLivingEntitySensor` default); the closest
/// visible entity that is a listed hostile inside its own distance becomes
/// `NEAREST_HOSTILE`, otherwise the memory is erased.
pub struct VillagerHostilesSensor;

impl Sensor for VillagerHostilesSensor {
    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let found = match brain.get(MemoryModuleType::NearestVisibleLivingEntities) {
            Some(MemoryValue::NearestVisible(list)) => list
                .find_closest(world, |e| {
                    let Some(threshold) = villager_hostile_distance(e.type_name) else {
                        return false;
                    };
                    let d = mob.distance_to_sqr_ref(e);
                    d <= threshold * threshold
                })
                .map(|e| e.id),
            _ => None,
        };
        brain.set_or_erase(
            MemoryModuleType::NearestHostile,
            found.map(MemoryValue::Entity),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::NearestHostile,
        ]
    }
}

/// `VillagerBabiesSensor` (`VillagerBabiesSensor`) — scan rate 20;
/// `VISIBLE_VILLAGER_BABIES` gets every visible baby villager.
pub struct VillagerBabiesSensor;

impl Sensor for VillagerBabiesSensor {
    fn paper_sensor_name(&self) -> Option<&'static str> {
        Some("villagerbabiessensor")
    }

    fn do_tick(&mut self, brain: &mut Brain, _mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let babies: Vec<i32> = match brain.get(MemoryModuleType::NearestVisibleLivingEntities) {
            Some(MemoryValue::NearestVisible(list)) => list
                .ids
                .iter()
                .filter_map(|&id| world.entity_ref(id))
                .filter(|e| e.type_name == "minecraft:villager" && e.is_baby)
                .map(|e| e.id)
                .collect(),
            _ => Vec::new(),
        };
        // `Brain.setMemoryInternal` (`Brain`): an empty collection value is cleared
        // (`isEmptyCollection`), so a villager with no baby in sight carries the memory *absent* —
        // which is what the play package's `VALUE_ABSENT` gate reads.
        if babies.is_empty() {
            brain.erase(MemoryModuleType::VisibleVillagerBabies);
            return;
        }
        brain.set(
            MemoryModuleType::VisibleVillagerBabies,
            MemoryValue::EntityList(babies),
        );
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::VisibleVillagerBabies,
        ]
    }
}

/// `GolemSensor` (`GolemSensor`) — scan rate 200; when a
/// visible living entity is an iron golem, `GOLEM_DETECTED_RECENTLY` is
/// refreshed with TTL 599.
pub struct GolemSensor;

impl Sensor for GolemSensor {
    fn scan_rate(&self) -> i64 {
        // `GOLEM_SCAN_RATE` (`GolemSensor`).
        200
    }

    fn do_tick(&mut self, brain: &mut Brain, _mob: &PathMob, world: &dyn MobWorld, _rng: &mut dyn RandomSource) {
        let golem = match brain.get(MemoryModuleType::NearestLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => ids
                .iter()
                .filter_map(|&id| world.entity_ref(id))
                .any(|e| e.type_name == "minecraft:iron_golem"),
            _ => false,
        };
        if golem {
            brain.set_with_expiry(MemoryModuleType::GolemDetectedRecently, MemoryValue::Bool(true), 599);
        }
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[
            MemoryModuleType::NearestLivingEntities,
            MemoryModuleType::GolemDetectedRecently,
        ]
    }
}
