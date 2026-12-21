//! Criterion triggers (`advancements/triggers/*`, 26.2): the typed `conditions` of a criterion,
//! the events the game raises, and the match of one against the other.
//!
//! Dispatch is per player and per trigger kind (`SimpleCriterionTrigger.trigger` over the
//! player's `activeTriggers` map): [`crate::PlayerAdvancements`] keeps one listener set per kind,
//! so an event costs nothing when no criterion of that kind is open for the player.
//!
//! Implemented kinds: `player_killed_entity`, `entity_killed_player`, `inventory_changed`,
//! `recipe_unlocked`, `location`, `changed_dimension`, `tick`, `consume_item`, `impossible`,
//! `placed_block`, `item_used_on_block`, `filled_bucket`, `tame_animal`, `villager_trade`,
//! `enter_block`, `recipe_crafted`, `bred_animals`, `effects_changed`, `used_ender_eye`,
//! `shot_crossbow`, `player_hurt_entity`, `entity_hurt_player`, `enchanted_item`,
//! `brewed_potion`, `construct_beacon`, `used_totem`, `nether_travel`, `fall_from_height`,
//! `levitation`, `started_riding`, `fishing_rod_hooked`, `killed_by_arrow`, `lightning_strike`,
//! `channeled_lightning`, `slept_in_bed`, `summoned_entity`, `player_generates_container_loot`,
//! `kill_mob_near_sculk_catalyst`, `avoid_vibration`, `thrown_item_picked_up_by_entity`,
//! `thrown_item_picked_up_by_player`, `item_durability_changed`, `using_item`,
//! `player_interacted_with_entity`, `bee_nest_destroyed`, `slide_down_block`,
//! `allay_drop_item_on_block`, `ride_entity_in_lava`, `fall_after_explosion`,
//! `player_sheared_equipment`, `cured_zombie_villager`, `default_block_use`, `any_block_use`.
//! Every other registry key parses to [`TriggerKind::Unmodelled`]: the file loads, the criterion
//! never listens (it can still be granted with `/advancement grant`).
//!
//! Predicates (`ContextAwarePredicate`, `ItemPredicate`, `DamageSourcePredicate`) are evaluated by
//! `mc-loot`, the same matchers the loot tables use.

use std::sync::{Arc, RwLock};

use mc_data::block::BlockState;
use rustc_hash::{FxHashMap, FxHashSet};
use mc_loot::{
    block_predicate_matches, conditions_match, damage_predicate_matches, damage_source_matches,
    item_predicate_matches, location_predicate_matches, mob_effects_match,
    parse_block_predicate,
    parse_condition_list, parse_damage_predicate_json, parse_damage_source_json, parse_distance_predicate_json,
    parse_double_bounds_json, parse_int_bounds_json, parse_item_predicate_json, parse_location_predicate_json, parse_mob_effects_json,
    ActiveEffect, BlockPredicate, Bounds, DamagePredicate, DamageSourceInfo,
    DamageSourcePredicate, DistancePredicate, EffectInstancePredicate, EntityInfo, ItemPredicate,
    LocationPredicate, LootCondition, LootContext, LootRng,
};
use mc_protocol::item::ItemStack;
use serde_json::Value;

use crate::model::{ident, ParseError};

/// The `BlockPredicate` of `enter_block`, `slide_down_block` and `bee_nest_destroyed`: the
/// optional `blocks` HolderSet and `state` keys of the trigger object itself
/// (`EnterBlockTrigger`, `SlideDownBlockTrigger`,
/// `BeeNestDestroyedTrigger`). The 26.2 `block` key is not read, as in the 26.3 codec.
fn trigger_block_predicate(c: &Value, trigger: &str) -> Result<Option<BlockPredicate>, ParseError> {
    let mut fields = serde_json::Map::new();
    for key in ["blocks", "state"] {
        if let Some(v) = c.get(key) {
            fields.insert(key.to_owned(), v.clone());
        }
    }
    if fields.is_empty() {
        return Ok(None);
    }
    parse_block_predicate(&Value::Object(fields))
        .map(Some)
        .map_err(|e| ParseError(format!("{trigger} blocks/state: {e}")))
}

/// String-keyed datapack tag overlay for advancement triggers whose registries
/// are not embedded in `mc_data::tags` (`minecraft:recipe`, `minecraft:loot_table`,
/// `minecraft:potion`). Keyed by `registry -> tag_id -> resolved member ids`.
pub type TriggerTagMap = FxHashMap<String, FxHashMap<String, FxHashSet<String>>>;

static TRIGGER_TAGS: RwLock<Option<Arc<TriggerTagMap>>> = RwLock::new(None);

/// Install or clear the resolved `#tag` sets used by `recipe_unlocked`,
/// `recipe_crafted`, `player_generates_container_loot`, and `brewed_potion`.
pub fn set_trigger_tags(tags: Option<TriggerTagMap>) {
    *TRIGGER_TAGS.write().unwrap_or_else(|e| e.into_inner()) = tags.map(Arc::new);
}

fn holder_matches(registry: &str, entries: &[String], target: &str) -> bool {
    let mut has_tag = false;
    for entry in entries {
        if entry == target {
            return true;
        }
        if entry.starts_with('#') {
            has_tag = true;
        }
    }
    if !has_tag {
        return false;
    }
    let Some(map) = TRIGGER_TAGS.read().unwrap_or_else(|e| e.into_inner()).clone() else {
        return false;
    };
    let Some(reg_tags) = map.get(registry) else {
        return false;
    };
    entries.iter().any(|entry| {
        entry
            .strip_prefix('#')
            .and_then(|tag| reg_tags.get(tag))
            .is_some_and(|members| members.contains(target))
    })
}

/// One element predicate of `PotionsPredicate.effects`.
#[derive(Debug, Clone)]
pub struct PotionEffectPred {
    pub id: Option<String>,
    pub amplifier: Bounds<i32>,
    pub duration: Bounds<i32>,
    pub ambient: Option<bool>,
    pub visible: Option<bool>,
}

fn parse_potion_effects(v: &Value) -> Result<Vec<PotionEffectPred>, ParseError> {
    let arr = v
        .as_array()
        .ok_or_else(|| ParseError("brewed_potion: `effects` must be a list".into()))?;
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr {
        let obj = elem
            .as_object()
            .ok_or_else(|| ParseError("brewed_potion: effect entry must be an object".into()))?;
        let id = match obj.get("id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(ident(s)),
            Some(_) => return Err(ParseError("brewed_potion: effect `id` must be a string".into())),
        };
        let amplifier = match obj.get("amplifier") {
            None | Some(Value::Null) => Bounds::any(),
            Some(a) => parse_int_bounds_json(a)
                .map_err(|e| ParseError(format!("brewed_potion effect amplifier: {e}")))?,
        };
        let duration = match obj.get("duration") {
            None | Some(Value::Null) => Bounds::any(),
            Some(d) => parse_int_bounds_json(d)
                .map_err(|e| ParseError(format!("brewed_potion effect duration: {e}")))?,
        };
        let ambient = obj.get("ambient").and_then(Value::as_bool);
        let visible = obj.get("visible").and_then(Value::as_bool);
        out.push(PotionEffectPred { id, amplifier, duration, ambient, visible });
    }
    Ok(out)
}

fn potion_effects_match(preds: &[PotionEffectPred], potion_name: &str) -> bool {
    if preds.is_empty() {
        return true;
    }
    let effects = mc_rules::consumables::POTIONS
        .iter()
        .find(|p| p.name == potion_name)
        .map_or(&[][..], |p| p.effects);
    preds.iter().all(|pred| {
        effects.iter().any(|&(eff_id, dur, amp)| {
            pred.id.as_deref().is_none_or(|want| want == eff_id)
                && pred.amplifier.matches(amp)
                && pred.duration.matches(dur)
                && pred.ambient.is_none_or(|a| !a)
                && pred.visible.is_none_or(|v| v)
        })
    })
}

/// A `RegistryCodecs.holderSet` field of a trigger condition (`Recipe.LIST_CODEC`,
/// `LootTable.LIST_CODEC`, `PotionsPredicate.potions`): a bare id, a `#tag`, or an array of them —
/// `HolderSet.CODEC` collapses a one-element set to the id. Every id is namespaced with the
/// vanilla default.
fn holder_set_ids(v: &Value, what: &str) -> Result<Vec<String>, ParseError> {
    let one = |v: &Value| -> Result<String, ParseError> {
        let s = v
            .as_str()
            .ok_or_else(|| ParseError(format!("{what}: not a string or a list of strings")))?;
        if let Some(tag) = s.strip_prefix('#') {
            return Ok(format!("#{}", ident(tag)));
        }
        Ok(ident(s))
    };
    match v {
        Value::String(_) => Ok(vec![one(v)?]),
        Value::Array(a) => {
            if a.is_empty() {
                return Err(ParseError(format!("{what}: empty list")));
            }
            a.iter().map(one).collect()
        }
        _ => Err(ParseError(format!("{what}: not a string or a list of strings"))),
    }
}

/// The trigger kinds (`CriteriaTriggers` registry keys the port knows about).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TriggerKind {
    Impossible,
    PlayerKilledEntity,
    EntityKilledPlayer,
    InventoryChanged,
    RecipeUnlocked,
    Location,
    ChangedDimension,
    Tick,
    ConsumeItem,
    /// `placed_block` (`ItemUsedOnLocationTrigger`, `PLACED_BLOCK`).
    PlacedBlock,
    /// `item_used_on_block` (`ItemUsedOnLocationTrigger`, `ITEM_USED_ON_BLOCK`).
    ItemUsedOnBlock,
    /// `filled_bucket` (`FilledBucketTrigger`, `FILLED_BUCKET`).
    FilledBucket,
    /// `player_generates_container_loot` (`LootTableTrigger`,
    /// `LootTableTrigger`).
    GeneratesContainerLoot,
    /// `used_ender_eye` (`UsedEnderEyeTrigger`, `USED_ENDER_EYE`).
    UsedEnderEye,
    /// `shot_crossbow` (`ShotCrossbowTrigger`, `SHOT_CROSSBOW`).
    ShotCrossbow,
    /// `tame_animal` (`TameAnimalTrigger`, `TAME_ANIMAL`).
    TameAnimal,
    /// `villager_trade` (`VillagerTrade`, `TRADE`).
    VillagerTrade,
    /// `enter_block` (`EnterBlockTrigger`, `ENTER_BLOCK`).
    EnterBlock,
    /// `recipe_crafted` (`RecipeCraftedTrigger`, `RECIPE_CRAFTED`).
    RecipeCrafted,
    /// `target_hit` (`TargetBlockTrigger`, `TARGET_BLOCK_HIT`,
    /// `TargetBlockTrigger`).
    TargetHit,
    /// `bred_animals` (`BredAnimalsTrigger`, `BRED_ANIMALS`).
    BredAnimals,
    /// `effects_changed` (`EffectsChangedTrigger`, `EFFECTS_CHANGED`).
    EffectsChanged,
    /// `player_hurt_entity` (`PlayerHurtEntityTrigger`).
    PlayerHurtEntity,
    /// `entity_hurt_player` (`EntityHurtPlayerTrigger`).
    EntityHurtPlayer,
    /// `enchanted_item` (`EnchantedItemTrigger`).
    EnchantedItem,
    /// `brewed_potion` (`BrewedPotionTrigger`).
    BrewedPotion,
    /// `construct_beacon` (`ConstructBeaconTrigger`).
    ConstructBeacon,
    /// `used_totem` (`UsedTotemTrigger`).
    UsedTotem,
    /// `nether_travel` (`DistanceTrigger`, `NETHER_TRAVEL`).
    NetherTravel,
    /// `fall_from_height` (`DistanceTrigger`, `FALL_FROM_HEIGHT`).
    FallFromHeight,
    /// `levitation` (`LevitationTrigger`).
    Levitation,
    /// `started_riding` (`StartRidingTrigger`).
    StartedRiding,
    /// `fishing_rod_hooked` (`FishingRodHookedTrigger`).
    FishingRodHooked,
    /// `killed_by_arrow` (`KilledByArrowTrigger`).
    KilledByArrow,
    /// `lightning_strike` (`LightningStrikeTrigger`).
    LightningStrike,
    /// `channeled_lightning` (`ChanneledLightningTrigger`).
    ChanneledLightning,
    /// `slept_in_bed` (`PlayerTrigger`, `SLEPT_IN_BED`).
    SleptInBed,
    /// `summoned_entity` (`SummonedEntityTrigger`).
    SummonedEntity,
    /// `kill_mob_near_sculk_catalyst` (`KilledTrigger`, `KILL_MOB_NEAR_SCULK_CATALYST`).
    KillMobNearSculkCatalyst,
    /// `avoid_vibration` (`PlayerTrigger`, `AVOID_VIBRATION`).
    AvoidVibration,
    /// `thrown_item_picked_up_by_entity` (`PickedUpItemTrigger`).
    ThrownItemPickedUpByEntity,
    /// `thrown_item_picked_up_by_player` (`PickedUpItemTrigger`).
    ThrownItemPickedUpByPlayer,
    /// `item_durability_changed` (`ItemDurabilityTrigger`).
    ItemDurabilityChanged,
    /// `using_item` (`UsingItemTrigger`).
    UsingItem,
    /// `player_interacted_with_entity` (`PlayerInteractTrigger`).
    PlayerInteractedWithEntity,
    /// `bee_nest_destroyed` (`BeeNestDestroyedTrigger`).
    BeeNestDestroyed,
    /// `slide_down_block` (`SlideDownBlockTrigger`, `HONEY_BLOCK_SLIDE`).
    SlideDownBlock,
    /// `allay_drop_item_on_block` (`ItemUsedOnLocationTrigger`, `ALLAY_DROP_ITEM_ON_BLOCK`).
    AllayDropItemOnBlock,
    /// `ride_entity_in_lava` (`DistanceTrigger`).
    RideEntityInLava,
    /// `fall_after_explosion` (`FallAfterExplosionTrigger`).
    FallAfterExplosion,
    /// `player_sheared_equipment` (`PlayerInteractTrigger`).
    PlayerShearedEquipment,
    /// `cured_zombie_villager` (`CuredZombieVillagerTrigger`).
    CuredZombieVillager,
    /// `default_block_use` (`DefaultBlockInteractionTrigger`).
    DefaultBlockUse,
    /// `any_block_use` (`AnyBlockInteractionTrigger`).
    AnyBlockUse,
    /// `voluntary_exile` (`CriteriaTriggers.RAID_OMEN`, a `PlayerTrigger`;
    /// `CriteriaTriggers`).
    VoluntaryExile,
    /// `hero_of_the_village` (`CriteriaTriggers.RAID_WIN`, a `PlayerTrigger`).
    HeroOfTheVillage,
    /// `spear_mobs` (`SpearMobsTrigger`, `SPEAR_MOBS_TRIGGER`).
    SpearMobs,
    /// `crafter_recipe_crafted` (`RecipeCraftedTrigger`, `CRAFTER_RECIPE_CRAFTED`): the same
    /// conditions as `recipe_crafted` but raised by the crafter block's own ejection path.
    CrafterRecipeCrafted,
    /// Any other `CriteriaTriggers` key: parsed, never dispatched.
    Unmodelled,
}

impl TriggerKind {
    /// Number of variants (sizes the per-player listener table). `Unmodelled` stays last, so this
    /// tracks the enum without a manual bump.
    pub const COUNT: usize = TriggerKind::Unmodelled as usize + 1;

    pub fn index(self) -> usize {
        self as usize
    }

    /// Kind of a registry key (`minecraft:` prefix optional).
    pub fn from_registry(name: &str) -> Self {
        match name.strip_prefix("minecraft:").unwrap_or(name) {
            "impossible" => TriggerKind::Impossible,
            "player_killed_entity" => TriggerKind::PlayerKilledEntity,
            "entity_killed_player" => TriggerKind::EntityKilledPlayer,
            "inventory_changed" => TriggerKind::InventoryChanged,
            "recipe_unlocked" => TriggerKind::RecipeUnlocked,
            "location" => TriggerKind::Location,
            "changed_dimension" => TriggerKind::ChangedDimension,
            "tick" => TriggerKind::Tick,
            "consume_item" => TriggerKind::ConsumeItem,
            "placed_block" => TriggerKind::PlacedBlock,
            "item_used_on_block" => TriggerKind::ItemUsedOnBlock,
            "filled_bucket" => TriggerKind::FilledBucket,
            "player_generates_container_loot" => TriggerKind::GeneratesContainerLoot,
            "used_ender_eye" => TriggerKind::UsedEnderEye,
            "shot_crossbow" => TriggerKind::ShotCrossbow,
            "tame_animal" => TriggerKind::TameAnimal,
            "villager_trade" => TriggerKind::VillagerTrade,
            "enter_block" => TriggerKind::EnterBlock,
            "recipe_crafted" => TriggerKind::RecipeCrafted,
            "crafter_recipe_crafted" => TriggerKind::CrafterRecipeCrafted,
            "target_hit" => TriggerKind::TargetHit,
            "bred_animals" => TriggerKind::BredAnimals,
            "effects_changed" => TriggerKind::EffectsChanged,
            "player_hurt_entity" => TriggerKind::PlayerHurtEntity,
            "entity_hurt_player" => TriggerKind::EntityHurtPlayer,
            "enchanted_item" => TriggerKind::EnchantedItem,
            "brewed_potion" => TriggerKind::BrewedPotion,
            "construct_beacon" => TriggerKind::ConstructBeacon,
            "used_totem" => TriggerKind::UsedTotem,
            "nether_travel" => TriggerKind::NetherTravel,
            "fall_from_height" => TriggerKind::FallFromHeight,
            "levitation" => TriggerKind::Levitation,
            "started_riding" => TriggerKind::StartedRiding,
            "fishing_rod_hooked" => TriggerKind::FishingRodHooked,
            "killed_by_arrow" => TriggerKind::KilledByArrow,
            "lightning_strike" => TriggerKind::LightningStrike,
            "channeled_lightning" => TriggerKind::ChanneledLightning,
            "slept_in_bed" => TriggerKind::SleptInBed,
            "summoned_entity" => TriggerKind::SummonedEntity,
            "kill_mob_near_sculk_catalyst" => TriggerKind::KillMobNearSculkCatalyst,
            "avoid_vibration" => TriggerKind::AvoidVibration,
            "thrown_item_picked_up_by_entity" => TriggerKind::ThrownItemPickedUpByEntity,
            "thrown_item_picked_up_by_player" => TriggerKind::ThrownItemPickedUpByPlayer,
            "item_durability_changed" => TriggerKind::ItemDurabilityChanged,
            "using_item" => TriggerKind::UsingItem,
            "player_interacted_with_entity" => TriggerKind::PlayerInteractedWithEntity,
            "bee_nest_destroyed" => TriggerKind::BeeNestDestroyed,
            "slide_down_block" => TriggerKind::SlideDownBlock,
            "allay_drop_item_on_block" => TriggerKind::AllayDropItemOnBlock,
            "ride_entity_in_lava" => TriggerKind::RideEntityInLava,
            "fall_after_explosion" => TriggerKind::FallAfterExplosion,
            "player_sheared_equipment" => TriggerKind::PlayerShearedEquipment,
            "cured_zombie_villager" => TriggerKind::CuredZombieVillager,
            "default_block_use" => TriggerKind::DefaultBlockUse,
            "any_block_use" => TriggerKind::AnyBlockUse,
            "voluntary_exile" => TriggerKind::VoluntaryExile,
            "hero_of_the_village" => TriggerKind::HeroOfTheVillage,
            "spear_mobs" => TriggerKind::SpearMobs,
            _ => TriggerKind::Unmodelled,
        }
    }

    /// Kinds that a criterion can listen on: the game raises an event for them.
    pub fn is_listened(self) -> bool {
        !matches!(self, TriggerKind::Impossible | TriggerKind::Unmodelled)
    }
}

/// `MinMaxBounds.Ints` for the three `slots` counters of `inventory_changed`.
#[derive(Debug)]
pub struct SlotBounds {
    pub occupied: Bounds<i32>,
    pub full: Bounds<i32>,
    pub empty: Bounds<i32>,
}

impl SlotBounds {
    /// Vanilla computes these counts before visiting listeners
    /// (`InventoryChangeTrigger`).
    /// Here the full count is already available; don't recount occupied slots
    /// for criteria that cannot observe either it or the derived empty count.
    #[inline]
    fn matches(&self, full: i32, total: usize, count_occupied: impl FnOnce() -> usize) -> bool {
        if !self.full.matches(full) {
            return false;
        }
        if self.empty.min.is_none()
            && self.empty.max.is_none()
            && self.occupied.min.is_none()
            && self.occupied.max.is_none()
        {
            return true;
        }
        let occupied = count_occupied();
        self.empty.matches((total - occupied) as i32) && self.occupied.matches(occupied as i32)
    }
}

/// The typed `conditions` of one criterion.
#[derive(Debug)]
pub enum Conditions {
    /// `impossible`: no event matches it.
    Impossible,
    /// `tick` and `location`: the optional `player` predicate only.
    Player { player: Option<Vec<LootCondition>> },
    /// `player_killed_entity` (`entity` = the victim) and `entity_killed_player`
    /// (`entity` = the killer): `KilledTrigger.TriggerInstance`.
    Killed {
        player: Option<Vec<LootCondition>>,
        entity: Option<Vec<LootCondition>>,
        killing_blow: Option<DamageSourcePredicate>,
    },
    /// `inventory_changed` (`InventoryChangeTrigger.TriggerInstance`).
    InventoryChanged {
        player: Option<Vec<LootCondition>>,
        slots: SlotBounds,
        items: Vec<ItemPredicate>,
    },
    /// `recipe_unlocked` (`RecipeUnlockedTrigger.TriggerInstance`): the 26.3 `recipes` holder
    /// set (`Recipe.LIST_CODEC`); a one-element set serializes as a bare id.
    RecipeUnlocked { player: Option<Vec<LootCondition>>, recipes: Vec<String> },
    /// `changed_dimension` (`ChangeDimensionTrigger.TriggerInstance`).
    ChangedDimension {
        player: Option<Vec<LootCondition>>,
        from: Option<String>,
        to: Option<String>,
    },
    /// `consume_item` (`ConsumeItemTrigger.TriggerInstance`).
    ConsumeItem { player: Option<Vec<LootCondition>>, item: Option<ItemPredicate> },
    /// `placed_block` and `item_used_on_block` (`ItemUsedOnLocationTrigger.TriggerInstance`):
    /// the optional `location` list, evaluated over the block's loot context.
    UsedOnLocation { player: Option<Vec<LootCondition>>, location: Option<Vec<LootCondition>> },
    /// `player_generates_container_loot` (`LootTableTrigger.TriggerInstance`,
    /// `LootTableTrigger`): the 26.3 `loot_tables` holder set.
    LootTableUsed { player: Option<Vec<LootCondition>>, loot_tables: Vec<String> },
    /// `filled_bucket` (`FilledBucketTrigger.TriggerInstance`): the optional `item` predicate on
    /// the bucket taken.
    FilledBucket { player: Option<Vec<LootCondition>>, item: Option<ItemPredicate> },
    /// `used_ender_eye` (`UsedEnderEyeTrigger.TriggerInstance`, 26.3): the `distance` bounds on
    /// the squared horizontal distance to the located feature (`UsedEnderEyeTrigger`).
    UsedEnderEye { player: Option<Vec<LootCondition>>, distance: Option<Bounds<f64>> },
    /// `shot_crossbow` (`ShotCrossbowTrigger.TriggerInstance`): the optional `item` predicate on the weapon.
    ShotCrossbow { player: Option<Vec<LootCondition>>, item: Option<ItemPredicate> },
    /// `spear_mobs` (`SpearMobsTrigger.TriggerInstance`): the optional `count` floor.
    SpearMobs { player: Option<Vec<LootCondition>>, count: Option<i32> },
    /// `tame_animal` (`TameAnimalTrigger.TriggerInstance`): the optional `entity` predicate on the animal.
    TameAnimal { player: Option<Vec<LootCondition>>, entity: Option<Vec<LootCondition>> },
    /// `villager_trade` (`VillagerTrade.TriggerInstance`): the optional `villager` predicate on the trader
    /// and the `item` predicate on the trade's result.
    VillagerTrade { player: Option<Vec<LootCondition>>, villager: Option<Vec<LootCondition>>, item: Option<ItemPredicate> },
    /// `enter_block` (`EnterBlockTrigger.TriggerInstance`): `block` (a holder of one block) and the
    /// `state` properties, folded into one [`BlockPredicate`] (`None` = neither present).
    EnterBlock { player: Option<Vec<LootCondition>>, block: Option<BlockPredicate> },
    /// `recipe_crafted` / `crafter_recipe_crafted` (`RecipeCraftedTrigger.TriggerInstance`):
    /// the 26.3 `recipes` holder set and the required ingredient predicates (each must be
    /// satisfied by a distinct used stack).
    RecipeCrafted { player: Option<Vec<LootCondition>>, recipes: Vec<String>, ingredients: Vec<ItemPredicate> },
    /// `target_hit` (`TargetBlockTrigger.TriggerInstance`,
    /// `TargetBlockTrigger`): the `signal_strength` bounds and the
    /// optional `projectile` predicate.
    TargetHit {
        player: Option<Vec<LootCondition>>,
        signal_strength: Bounds<i32>,
        projectile: Option<Vec<LootCondition>>,
    },
    /// `bred_animals` (`BredAnimalsTrigger.TriggerInstance`): the two parents (symmetric order)
    /// and the child (`child` absent matches a null child too).
    BredAnimals {
        player: Option<Vec<LootCondition>>,
        parent: Option<Vec<LootCondition>>,
        partner: Option<Vec<LootCondition>>,
        child: Option<Vec<LootCondition>>,
    },
    /// `effects_changed` (`EffectsChangedTrigger.TriggerInstance`): the `effects` map over the
    /// player's active effects and the optional `source` entity predicate.
    EffectsChanged {
        player: Option<Vec<LootCondition>>,
        effects: Vec<(String, EffectInstancePredicate)>,
        source: Option<Vec<LootCondition>>,
    },
    /// `player_hurt_entity` and `entity_hurt_player` (`PlayerHurtEntityTrigger` /
    /// `EntityHurtPlayerTrigger`): the optional `damage` predicate and, for
    /// `player_hurt_entity` only, the optional `entity` predicate on the victim.
    HurtEntity {
        player: Option<Vec<LootCondition>>,
        damage: Option<DamagePredicate>,
        entity: Option<Vec<LootCondition>>,
    },
    /// `brewed_potion` (`BrewedPotionTrigger.TriggerInstance`): the 26.3 `PotionsPredicate`
    /// `potions` holder set and optional `effects` list.
    BrewedPotion {
        player: Option<Vec<LootCondition>>,
        potions: Option<Vec<String>>,
        effects: Option<Vec<PotionEffectPred>>,
    },
    EnchantedItem { player: Option<Vec<LootCondition>>, item: Option<ItemPredicate>, levels: Bounds<i32> },
    /// `construct_beacon` (`ConstructBeaconTrigger.TriggerInstance`): `level` bounds.
    ConstructBeacon { player: Option<Vec<LootCondition>>, level: Bounds<i32> },
    /// `used_totem` (`UsedTotemTrigger.TriggerInstance`): the optional `item`.
    UsedTotem { player: Option<Vec<LootCondition>>, item: Option<ItemPredicate> },
    /// `nether_travel` / `fall_from_height` (`DistanceTrigger.TriggerInstance`):
    /// `start_position` and `distance`.
    Distance {
        player: Option<Vec<LootCondition>>,
        start_position: Option<LocationPredicate>,
        distance: Option<DistancePredicate>,
    },
    /// `levitation` (`LevitationTrigger.TriggerInstance`): `distance` from the
    /// effect's start and the effect `duration` in ticks.
    Levitation {
        player: Option<Vec<LootCondition>>,
        distance: Option<DistancePredicate>,
        duration: Bounds<i32>,
    },
    /// `started_riding` / `slept_in_bed` / `voluntary_exile` / `hero_of_the_village`
    /// (`PlayerTrigger.TriggerInstance`): the
    /// optional `player` predicate only.
    PlayerOnly { player: Option<Vec<LootCondition>> },
    /// `fishing_rod_hooked` (`FishingRodHookedTrigger.TriggerInstance`).
    FishingRodHooked {
        player: Option<Vec<LootCondition>>,
        rod: Option<ItemPredicate>,
        entity: Option<Vec<LootCondition>>,
        item: Option<ItemPredicate>,
    },
    /// `killed_by_arrow` (`KilledByArrowTrigger.TriggerInstance`): `victims` are
    /// satisfiable in any order, `unique_entity_types` bounds their distinct types.
    KilledByArrow {
        player: Option<Vec<LootCondition>>,
        victims: Vec<Vec<LootCondition>>,
        unique_entity_types: Bounds<i32>,
        fired_from_weapon: Option<ItemPredicate>,
    },
    /// `lightning_strike` (`LightningStrikeTrigger.TriggerInstance`).
    LightningStrike {
        player: Option<Vec<LootCondition>>,
        lightning: Option<Vec<LootCondition>>,
        bystander: Option<Vec<LootCondition>>,
    },
    /// `channeled_lightning` (`ChanneledLightningTrigger.TriggerInstance`).
    ChanneledLightning { player: Option<Vec<LootCondition>>, victims: Vec<Vec<LootCondition>> },
    /// `summoned_entity` (`SummonedEntityTrigger.TriggerInstance`): the optional `entity`
    /// predicate on the summoned entity.
    SummonedEntity { player: Option<Vec<LootCondition>>, entity: Option<Vec<LootCondition>> },
    /// `thrown_item_picked_up_by_entity` / `thrown_item_picked_up_by_player`
    /// (`PickedUpItemTrigger.TriggerInstance`): the `item` the player threw and the `entity`
    /// predicate on the picker.
    PickedUpItem {
        player: Option<Vec<LootCondition>>,
        item: Option<ItemPredicate>,
        entity: Option<Vec<LootCondition>>,
    },
    /// `item_durability_changed` (`ItemDurabilityTrigger.TriggerInstance`): `item`, the remaining
    /// `durability` and the `delta` of the damage value.
    ItemDurabilityChanged {
        player: Option<Vec<LootCondition>>,
        item: Option<ItemPredicate>,
        durability: Bounds<i32>,
        delta: Bounds<i32>,
    },
    /// `using_item` (`UsingItemTrigger.TriggerInstance`): the optional `item` predicate.
    UsingItem { player: Option<Vec<LootCondition>>, item: Option<ItemPredicate> },
    /// `player_interacted_with_entity` and `player_sheared_equipment`
    /// (`PlayerInteractTrigger.TriggerInstance`): `item` and the `entity` predicate.
    PlayerInteracted {
        player: Option<Vec<LootCondition>>,
        item: Option<ItemPredicate>,
        entity: Option<Vec<LootCondition>>,
    },
    /// `bee_nest_destroyed` (`BeeNestDestroyedTrigger.TriggerInstance`): `blocks` and `state`
    /// (folded into one [`BlockPredicate`]), `item` and `num_bees_inside`.
    BeeNestDestroyed {
        player: Option<Vec<LootCondition>>,
        block: Option<BlockPredicate>,
        item: Option<ItemPredicate>,
        bees_inside: Bounds<i32>,
    },
    /// `slide_down_block` (`SlideDownBlockTrigger.TriggerInstance`): the `block` holder and its
    /// `state` properties, folded into one [`BlockPredicate`].
    SlideDownBlock { player: Option<Vec<LootCondition>>, block: Option<BlockPredicate> },
    /// `fall_after_explosion` (`FallAfterExplosionTrigger.TriggerInstance`).
    FallAfterExplosion {
        player: Option<Vec<LootCondition>>,
        start_position: Option<LocationPredicate>,
        distance: Option<DistancePredicate>,
        cause: Option<Vec<LootCondition>>,
    },
    /// `cured_zombie_villager` (`CuredZombieVillagerTrigger.TriggerInstance`).
    CuredZombieVillager {
        player: Option<Vec<LootCondition>>,
        zombie: Option<Vec<LootCondition>>,
        villager: Option<Vec<LootCondition>>,
    },
    /// `default_block_use` and `any_block_use` (`DefaultBlockInteractionTrigger` /
    /// `AnyBlockInteractionTrigger`): the optional `location` list.
    BlockUse { player: Option<Vec<LootCondition>>, location: Option<Vec<LootCondition>> },
    /// A registry key the port does not dispatch yet.
    Unmodelled,
}

/// One criterion's trigger: its kind and typed conditions (`Criterion`).
#[derive(Debug)]
pub struct TriggerInstance {
    pub kind: TriggerKind,
    pub conditions: Conditions,
    /// Why this criterion is not modelled: a predicate shape the loot predicate parser does not
    /// cover (`type_specific/player`, `distance`, `nbt`, …). Such a criterion loads, never fires,
    /// and can still be granted by command.
    pub unmodelled: Option<String>,
}

impl TriggerInstance {
    /// Parse a criterion's `trigger` registry key and its `conditions` object. An unknown
    /// registry key is an error (vanilla refuses the file); a predicate the port does not model
    /// makes the criterion [`TriggerKind::Unmodelled`] with the reason.
    pub fn parse(trigger: &str, conditions: Option<&Value>) -> Result<Self, ParseError> {
        match Self::parse_modelled(trigger, conditions) {
            Ok(inst) => Ok(inst),
            Err(e) if TriggerKind::from_registry(trigger) == TriggerKind::Unmodelled && !is_known(trigger) => Err(e),
            Err(e) => Ok(TriggerInstance {
                kind: TriggerKind::Unmodelled,
                conditions: Conditions::Unmodelled,
                unmodelled: Some(e.0),
            }),
        }
    }

    fn parse_modelled(trigger: &str, conditions: Option<&Value>) -> Result<Self, ParseError> {
        let kind = TriggerKind::from_registry(trigger);
        let c = conditions.cloned().unwrap_or(Value::Object(Default::default()));
        let get = |k: &str| c.get(k);
        let player = match get("player") {
            None => None,
            Some(v) => Some(parse_condition_list(v).map_err(|e| ParseError(format!("{trigger} player: {e}")))?),
        };
        let list = |k: &str| -> Result<Option<Vec<LootCondition>>, ParseError> {
            match get(k) {
                None => Ok(None),
                Some(v) => Ok(Some(
                    parse_condition_list(v).map_err(|e| ParseError(format!("{trigger} {k}: {e}")))?,
                )),
            }
        };
        let conditions = match kind {
            TriggerKind::Impossible => Conditions::Impossible,
            TriggerKind::Tick | TriggerKind::Location => Conditions::Player { player },
            TriggerKind::PlayerKilledEntity | TriggerKind::EntityKilledPlayer => Conditions::Killed {
                player,
                entity: list("entity")?,
                killing_blow: match get("killing_blow") {
                    None => None,
                    Some(v) => Some(
                        parse_damage_source_json(v).map_err(|e| ParseError(format!("{trigger} killing_blow: {e}")))?,
                    ),
                },
            },
            TriggerKind::InventoryChanged => {
                let bounds = |k: &str| -> Result<Bounds<i32>, ParseError> {
                    match get("slots").and_then(|s| s.get(k)) {
                        None => Ok(Bounds { min: None, max: None }),
                        Some(v) => parse_int_bounds_json(v).map_err(|e| ParseError(format!("slots.{k}: {e}"))),
                    }
                };
                let items = match get("items") {
                    None => Vec::new(),
                    Some(v) => v
                        .as_array()
                        .ok_or_else(|| ParseError("inventory_changed items must be a list".into()))?
                        .iter()
                        .map(parse_item_predicate_json)
                        .collect::<Result<_, _>>()?,
                };
                Conditions::InventoryChanged {
                    player,
                    slots: SlotBounds {
                        occupied: bounds("occupied")?,
                        full: bounds("full")?,
                        empty: bounds("empty")?,
                    },
                    items,
                }
            }
            TriggerKind::RecipeUnlocked => {
                // 26.3 `recipes` is a holder set (`RecipeUnlockedTrigger`,
                // `Recipe.LIST_CODEC`): a bare id or an array. 26.2's `recipe` is still read.
                let recipes = match get("recipes").or_else(|| get("recipe")) {
                    None | Some(Value::Null) => return Err(ParseError("recipe_unlocked: recipe missing".into())),
                    Some(v) => holder_set_ids(v, "recipe_unlocked recipes")?,
                };
                Conditions::RecipeUnlocked { player, recipes }
            }
            TriggerKind::ChangedDimension => Conditions::ChangedDimension {
                player,
                from: get("from").and_then(Value::as_str).map(ident),
                to: get("to").and_then(Value::as_str).map(ident),
            },
            TriggerKind::ConsumeItem => Conditions::ConsumeItem {
                player,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("consume_item item: {e}")))?),
                },
            },
            TriggerKind::PlacedBlock | TriggerKind::ItemUsedOnBlock | TriggerKind::AllayDropItemOnBlock => Conditions::UsedOnLocation {
                player,
                location: list("location")?,
            },
            TriggerKind::FilledBucket => Conditions::FilledBucket {
                player,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("filled_bucket item: {e}")))?),
                },
            },
            TriggerKind::GeneratesContainerLoot => Conditions::LootTableUsed {
                player,
                // 26.3 renamed the field to `loot_tables` and made it a holder set
                // (`LootTableTrigger`, `LootTable.LIST_CODEC`); 26.2's
                // `loot_table` is still read.
                loot_tables: match get("loot_tables").or_else(|| get("loot_table")) {
                    None | Some(Value::Null) => {
                        return Err(ParseError("player_generates_container_loot: loot_table missing".into()));
                    }
                    Some(v) => holder_set_ids(v, "player_generates_container_loot loot_tables")?,
                },
            },
            TriggerKind::UsedEnderEye => {
                // 26.3 `MinMaxBounds.Doubles.CODEC.optionalFieldOf("distance", ANY)`
                // (`UsedEnderEyeTrigger`); the trigger matches the squared horizontal
                // distance to the located feature. 26.2's `item` predicate is gone.
                if get("item").is_some() {
                    return Err(ParseError("used_ender_eye: the 26.2 `item` predicate is not modelled".into()));
                }
                Conditions::UsedEnderEye {
                    player,
                    distance: match get("distance") {
                        None => None,
                        Some(v) => Some(
                            parse_double_bounds_json(v)
                                .map_err(|e| ParseError(format!("used_ender_eye distance: {e}")))?,
                        ),
                    },
                }
            }
            TriggerKind::ShotCrossbow => Conditions::ShotCrossbow {
                player,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("shot_crossbow item: {e}")))?),
                },
            },
            TriggerKind::SpearMobs => Conditions::SpearMobs {
                player,
                count: match get("count") {
                    None => None,
                    Some(v) => Some(
                        v.as_i64()
                            .filter(|n| *n >= 1)
                            .and_then(|n| i32::try_from(n).ok())
                            .ok_or_else(|| ParseError("spear_mobs: count must be a positive int".into()))?,
                    ),
                },
            },
            TriggerKind::TameAnimal => Conditions::TameAnimal { player, entity: list("entity")? },
            TriggerKind::VillagerTrade => Conditions::VillagerTrade {
                player,
                villager: list("villager")?,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("villager_trade item: {e}")))?),
                },
            },
            TriggerKind::EnterBlock => Conditions::EnterBlock {
                player,
                block: trigger_block_predicate(&c, "enter_block")?,
            },
            TriggerKind::RecipeCrafted | TriggerKind::CrafterRecipeCrafted => {
                // 26.3 `recipes` is a holder set (`RecipeCraftedTrigger`,
                // `Recipe.LIST_CODEC`): a bare id or an array. `crafter_recipe_crafted` shares
                // this trigger class (`CriteriaTriggers.CRAFTER_RECIPE_CRAFTED`), raised by the
                // crafter block's ejection path.
                let recipes = match get("recipes") {
                    None | Some(Value::Null) => return Err(ParseError("recipe_crafted: recipes missing".into())),
                    Some(v) => holder_set_ids(v, "recipe_crafted recipes")?,
                };
                let ingredients = match get("ingredients") {
                    None => Vec::new(),
                    Some(v) => v
                        .as_array()
                        .ok_or_else(|| ParseError("recipe_crafted ingredients must be a list".into()))?
                        .iter()
                        .map(parse_item_predicate_json)
                        .collect::<Result<_, _>>()
                        .map_err(|e| ParseError(format!("recipe_crafted ingredients: {e}")))?,
                };
                Conditions::RecipeCrafted { player, recipes, ingredients }
            }
            // `MinMaxBounds.Ints.CODEC.optionalFieldOf("signal_strength",
            // MinMaxBounds.Ints.ANY)` (`TargetBlockTrigger`).
            TriggerKind::TargetHit => Conditions::TargetHit {
                player,
                signal_strength: match get("signal_strength") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v)
                        .map_err(|e| ParseError(format!("target_hit signal_strength: {e}")))?,
                },
                projectile: list("projectile")?,
            },
            TriggerKind::BredAnimals => Conditions::BredAnimals {
                player,
                parent: list("parent")?,
                partner: list("partner")?,
                child: list("child")?,
            },
            TriggerKind::EffectsChanged => Conditions::EffectsChanged {
                player,
                effects: match get("effects") {
                    None => Vec::new(),
                    Some(v) => parse_mob_effects_json(v)
                        .map_err(|e| ParseError(format!("effects_changed effects: {e}")))?,
                },
                source: list("source")?,
            },
            TriggerKind::PlayerHurtEntity | TriggerKind::EntityHurtPlayer => Conditions::HurtEntity {
                player,
                damage: match get("damage") {
                    None => None,
                    Some(v) => Some(
                        parse_damage_predicate_json(v)
                            .map_err(|e| ParseError(format!("{trigger} damage: {e}")))?,
                    ),
                },
                entity: list("entity")?,
            },
            TriggerKind::EnchantedItem => Conditions::EnchantedItem {
                player,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("enchanted_item item: {e}")))?),
                },
                levels: match get("levels") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v).map_err(|e| ParseError(format!("enchanted_item levels: {e}")))?,
                },
            },
            TriggerKind::BrewedPotion => {
                // 26.3 `PotionsPredicate`: optional `potions` holder set and
                // optional `effects` collection predicate.
                let (potions, effects) = match get("potion") {
                    None | Some(Value::Null) => (None, None),
                    Some(Value::String(s)) => (Some(holder_set_ids(&Value::String(s.clone()), "brewed_potion potions")?), None),
                    Some(Value::Object(o)) => {
                        let potions = match o.get("potions") {
                            None | Some(Value::Null) => None,
                            Some(v) => Some(holder_set_ids(v, "brewed_potion potions")?),
                        };
                        let effects = match o.get("effects") {
                            None | Some(Value::Null) => None,
                            Some(v) => Some(parse_potion_effects(v)?),
                        };
                        (potions, effects)
                    }
                    Some(_) => return Err(ParseError("brewed_potion: `potion` must be a string or an object".into())),
                };
                Conditions::BrewedPotion { player, potions, effects }
            }
            TriggerKind::ConstructBeacon => Conditions::ConstructBeacon {
                player,
                level: match get("level") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v).map_err(|e| ParseError(format!("construct_beacon level: {e}")))?,
                },
            },
            TriggerKind::UsedTotem => Conditions::UsedTotem {
                player,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("used_totem item: {e}")))?),
                },
            },
            TriggerKind::NetherTravel | TriggerKind::FallFromHeight | TriggerKind::RideEntityInLava => Conditions::Distance {
                player,
                start_position: match get("start_position") {
                    None => None,
                    Some(v) => Some(
                        parse_location_predicate_json(v)
                            .map_err(|e| ParseError(format!("{trigger} start_position: {e}")))?,
                    ),
                },
                distance: match get("distance") {
                    None => None,
                    Some(v) => Some(
                        parse_distance_predicate_json(v)
                            .map_err(|e| ParseError(format!("{trigger} distance: {e}")))?,
                    ),
                },
            },
            TriggerKind::Levitation => Conditions::Levitation {
                player,
                distance: match get("distance") {
                    None => None,
                    Some(v) => Some(
                        parse_distance_predicate_json(v)
                            .map_err(|e| ParseError(format!("levitation distance: {e}")))?,
                    ),
                },
                duration: match get("duration") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v).map_err(|e| ParseError(format!("levitation duration: {e}")))?,
                },
            },
            TriggerKind::StartedRiding
            | TriggerKind::SleptInBed
            | TriggerKind::VoluntaryExile
            | TriggerKind::HeroOfTheVillage => Conditions::PlayerOnly { player },
            TriggerKind::FishingRodHooked => Conditions::FishingRodHooked {
                player,
                rod: match get("rod") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("fishing_rod_hooked rod: {e}")))?),
                },
                entity: list("entity")?,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("fishing_rod_hooked item: {e}")))?),
                },
            },
            TriggerKind::KilledByArrow => Conditions::KilledByArrow {
                player,
                victims: match get("victims") {
                    None => Vec::new(),
                    Some(v) => v
                        .as_array()
                        .ok_or_else(|| ParseError("killed_by_arrow victims must be a list".into()))?
                        .iter()
                        .map(parse_condition_list)
                        .collect::<Result<_, _>>()
                        .map_err(|e| ParseError(format!("killed_by_arrow victims: {e}")))?,
                },
                unique_entity_types: match get("unique_entity_types") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v)
                        .map_err(|e| ParseError(format!("killed_by_arrow unique_entity_types: {e}")))?,
                },
                fired_from_weapon: match get("fired_from_weapon") {
                    None => None,
                    Some(v) => Some(
                        parse_item_predicate_json(v)
                            .map_err(|e| ParseError(format!("killed_by_arrow fired_from_weapon: {e}")))?,
                    ),
                },
            },
            TriggerKind::LightningStrike => Conditions::LightningStrike {
                player,
                lightning: list("lightning")?,
                bystander: list("bystander")?,
            },
            TriggerKind::ChanneledLightning => Conditions::ChanneledLightning {
                player,
                victims: match get("victims") {
                    None => Vec::new(),
                    Some(v) => v
                        .as_array()
                        .ok_or_else(|| ParseError("channeled_lightning victims must be a list".into()))?
                        .iter()
                        .map(parse_condition_list)
                        .collect::<Result<_, _>>()
                        .map_err(|e| ParseError(format!("channeled_lightning victims: {e}")))?,
                },
            },
            TriggerKind::SummonedEntity => Conditions::SummonedEntity { player, entity: list("entity")? },
            TriggerKind::KillMobNearSculkCatalyst => Conditions::Killed {
                player,
                entity: list("entity")?,
                killing_blow: match get("killing_blow") {
                    None => None,
                    Some(v) => Some(
                        parse_damage_source_json(v)
                            .map_err(|e| ParseError(format!("kill_mob_near_sculk_catalyst killing_blow: {e}")))?,
                    ),
                },
            },
            TriggerKind::AvoidVibration => Conditions::PlayerOnly { player },
            TriggerKind::ThrownItemPickedUpByEntity | TriggerKind::ThrownItemPickedUpByPlayer => {
                Conditions::PickedUpItem {
                    player,
                    item: match get("item") {
                        None => None,
                        Some(v) => Some(
                            parse_item_predicate_json(v)
                                .map_err(|e| ParseError(format!("{trigger} item: {e}")))?,
                        ),
                    },
                    entity: list("entity")?,
                }
            }
            TriggerKind::ItemDurabilityChanged => Conditions::ItemDurabilityChanged {
                player,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(
                        parse_item_predicate_json(v)
                            .map_err(|e| ParseError(format!("item_durability_changed item: {e}")))?,
                    ),
                },
                durability: match get("durability") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v)
                        .map_err(|e| ParseError(format!("item_durability_changed durability: {e}")))?,
                },
                delta: match get("delta") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v)
                        .map_err(|e| ParseError(format!("item_durability_changed delta: {e}")))?,
                },
            },
            TriggerKind::UsingItem => Conditions::UsingItem {
                player,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(parse_item_predicate_json(v).map_err(|e| ParseError(format!("using_item item: {e}")))?),
                },
            },
            TriggerKind::PlayerInteractedWithEntity | TriggerKind::PlayerShearedEquipment => {
                Conditions::PlayerInteracted {
                    player,
                    item: match get("item") {
                        None => None,
                        Some(v) => Some(
                            parse_item_predicate_json(v)
                                .map_err(|e| ParseError(format!("{trigger} item: {e}")))?,
                        ),
                    },
                    entity: list("entity")?,
                }
            }
            TriggerKind::BeeNestDestroyed => Conditions::BeeNestDestroyed {
                player,
                block: trigger_block_predicate(&c, "bee_nest_destroyed")?,
                item: match get("item") {
                    None => None,
                    Some(v) => Some(
                        parse_item_predicate_json(v)
                            .map_err(|e| ParseError(format!("bee_nest_destroyed item: {e}")))?,
                    ),
                },
                bees_inside: match get("num_bees_inside") {
                    None => Bounds::any(),
                    Some(v) => parse_int_bounds_json(v)
                        .map_err(|e| ParseError(format!("bee_nest_destroyed num_bees_inside: {e}")))?,
                },
            },
            TriggerKind::SlideDownBlock => Conditions::SlideDownBlock {
                player,
                block: trigger_block_predicate(&c, "slide_down_block")?,
            },
            TriggerKind::FallAfterExplosion => Conditions::FallAfterExplosion {
                player,
                start_position: match get("start_position") {
                    None => None,
                    Some(v) => Some(
                        parse_location_predicate_json(v)
                            .map_err(|e| ParseError(format!("fall_after_explosion start_position: {e}")))?,
                    ),
                },
                distance: match get("distance") {
                    None => None,
                    Some(v) => Some(
                        parse_distance_predicate_json(v)
                            .map_err(|e| ParseError(format!("fall_after_explosion distance: {e}")))?,
                    ),
                },
                cause: list("cause")?,
            },
            TriggerKind::CuredZombieVillager => Conditions::CuredZombieVillager {
                player,
                zombie: list("zombie")?,
                villager: list("villager")?,
            },
            TriggerKind::DefaultBlockUse | TriggerKind::AnyBlockUse => {
                Conditions::BlockUse { player, location: list("location")? }
            }
            TriggerKind::Unmodelled => Conditions::Unmodelled,
        };
        Ok(TriggerInstance { kind, conditions, unmodelled: None })
    }
}

/// Whether `name` is one of the 58 vanilla `CriteriaTriggers` keys.
fn is_known(name: &str) -> bool {
    crate::model::VANILLA_TRIGGERS.contains(&name.strip_prefix("minecraft:").unwrap_or(name))
}

/// What a criterion's predicates read from the event's subject: `EntityPredicate.createContext
/// (player, entity)` sets ORIGIN to the subject player's position (`EntityPredicate`),
/// so the `distance` predicate measures every entity from the player. The world reads are the
/// subject level's: block states at absolute positions, the biome id at one, and the structure
/// piece lookup of `StructureManager.getStructureWithPieceAt` (`StructureManager`).
pub struct TriggerScope<'a> {
    /// `ORIGIN`: the subject player's feet position.
    pub origin: [f64; 3],
    /// `Level.getBlockState` at an absolute block position.
    pub block_at: &'a dyn Fn(i32, i32, i32) -> Option<BlockState>,
    /// `ServerLevel.getBiome` at an absolute block position (the `minecraft:worldgen/biome`
    /// synced id).
    pub biome_at: &'a dyn Fn(i32, i32, i32) -> Option<u16>,
    /// `structures_at(x,y,z, match)`: any structure piece covering the position from a structure
    /// `match` accepts.
    pub structures_at: &'a dyn Fn(i32, i32, i32, &dyn Fn(&str) -> bool) -> bool,
}

/// The loot context of one entity in a criterion check (`EntityPredicate.createContext`).
fn ctx_for<'a>(e: &'a EntityInfo<'a>, scope: &'a TriggerScope<'a>) -> LootContext<'a> {
    LootContext {
        this_entity: Some(e),
        origin: Some(scope.origin),
        block_at_pos: Some(scope.block_at),
        biome_at: Some(scope.biome_at),
        structures_at: Some(scope.structures_at),
        dimension: e.dimension,
        ..Default::default()
    }
}

/// The inventory an `inventory_changed` event reports (`InventoryChangeTrigger.trigger`):
/// the player's container stacks (empty slots are `None`), the stack that changed, and how many
/// of the occupied slots are full (count ≥ max stack size, computed by the caller).
pub struct InventoryView<'a> {
    pub stacks: &'a [Option<&'a ItemStack>],
    pub full: i32,
    pub changed: Option<&'a ItemStack>,
}

/// A game event a criterion can listen to.
pub enum Event<'a> {
    /// `ServerPlayer.doTick`: `CriteriaTriggers.TICK.trigger`.
    Tick,
    /// `ServerPlayer.doTick` every 20 ticks: `CriteriaTriggers.LOCATION.trigger`.
    Location,
    /// `ServerPlayer.containerListener.slotChanged` on the player's inventory.
    InventoryChanged(InventoryView<'a>),
    /// `ServerPlayer.awardKillScore` (`PLAYER_KILLED_ENTITY`, `other` = victim) and
    /// `Entity.killedEntity` for a player victim (`ENTITY_KILLED_PLAYER`, `other` = killer).
    Killed {
        kind: TriggerKind,
        other: &'a EntityInfo<'a>,
        damage: &'a DamageSourceInfo<'a>,
    },
    /// `ServerPlayer.triggerDimensionChangeTriggers` (`from`/`to` are dimension keys).
    ChangedDimension { from: &'a str, to: &'a str },
    /// `ServerRecipeBook` unlocked this recipe (`recipe` is the namespaced key).
    RecipeUnlocked { recipe: &'a str },
    /// `Consumable.onConsume` (`CONSUME_ITEM`).
    ConsumeItem { stack: &'a ItemStack },
    /// `ItemUsedOnLocationTrigger.trigger` (`PLACED_BLOCK`, `ITEM_USED_ON_BLOCK`): the block at
    /// `origin` as it stands at the call (`level.getBlockState(pos)`), and the stack used.
    UsedOnLocation { kind: TriggerKind, origin: [i32; 3], state: BlockState, tool: &'a ItemStack },
    /// `FilledBucketTrigger` (`FILLED_BUCKET`): the bucket the player took (`BucketItem`,
    /// `Bucketable`).
    FilledBucket { stack: &'a ItemStack },
    /// `LootTableTrigger.trigger` (`LootTableTrigger`): the container's table key.
    GeneratedContainerLoot { table: &'a str },
    /// `UsedEnderEyeTrigger` (`USED_ENDER_EYE`, `EnderEyeItem`): the squared
    /// horizontal distance from the player to the located feature
    /// (`UsedEnderEyeTrigger`).
    UsedEnderEye { sqr_distance: f64 },
    /// `ShotCrossbowTrigger` (`SHOT_CROSSBOW`, `CrossbowItem`): the fired crossbow.
    ShotCrossbow { stack: &'a ItemStack },
    /// `SpearMobsTrigger.trigger` (`SpearMobsTrigger`): the living entities the charge stabbed.
    SpearMobs { count: i32 },
    /// `TameAnimalTrigger` (`TAME_ANIMAL`, `TamableAnimal`): the animal the player tamed.
    TameAnimal { entity: &'a EntityInfo<'a> },
    /// `VillagerTrade` (`TRADE`, `AbstractVillager`): the trader and the offer's result.
    VillagerTrade { villager: &'a EntityInfo<'a>, result: &'a ItemStack },
    /// `EnterBlockTrigger` (`ENTER_BLOCK`, `ServerPlayer.onInsideBlock`): the state of a
    /// block the player's box is inside.
    EnterBlock { state: BlockState },
    /// `RecipeCraftedTrigger` (`RECIPE_CRAFTED`, `ServerPlayer.triggerRecipeCrafted`
    /// ): the recipe id and the used ingredient stacks (`craftSlots.getItems()` at
    /// the take).
    RecipeCrafted { recipe: &'a str, ingredients: &'a [ItemStack] },
    /// `RecipeCraftedTrigger` (`CRAFTER_RECIPE_CRAFTED`, `CrafterBlock`): the
    /// crafter's recipe id and grid items, raised for every player in the 17-block cube.
    CrafterRecipeCrafted { recipe: &'a str, ingredients: &'a [ItemStack] },
    /// `BredAnimalsTrigger` (`BRED_ANIMALS`, `Animal.finalizeSpawnChildFromBreeding`):
    /// both parents and the child (`None` = `getBreedOffspring` returned null).
    BredAnimals {
        parent: &'a EntityInfo<'a>,
        partner: &'a EntityInfo<'a>,
        child: Option<&'a EntityInfo<'a>>,
    },
    /// `EffectsChangedTrigger` (`EFFECTS_CHANGED`, `ServerPlayer.onEffectAdded/Updated/Removed`
    /// ): the player's active effects at the change and the causing entity.
    EffectsChanged { effects: &'a [(String, ActiveEffect)], source: Option<&'a EntityInfo<'a>> },
    /// `PlayerHurtEntityTrigger` / `EntityHurtPlayerTrigger` (`LivingEntity.hurtServer`
    /// ): the damage source, the pre-block and post-block amounts, and the
    /// victim (`player_hurt_entity` only).
    HurtEntity {
        kind: TriggerKind,
        victim: Option<&'a EntityInfo<'a>>,
        source: &'a DamageSourceInfo<'a>,
        original: f32,
        actual: f32,
        blocked: bool,
    },
    /// `EnchantedItemTrigger` (`EnchantmentMenu`): the enchanted item and `button + 1`.
    EnchantedItem { stack: &'a ItemStack, levels: i32 },
    /// `TargetBlockTrigger.trigger` (`TargetBlockTrigger`): the
    /// projectile that hit the block and the redstone strength the target
    /// emitted (`TargetBlock.onProjectileHit`, `TargetBlock`).
    TargetHit { projectile: &'a EntityInfo<'a>, signal_strength: i32 },
    /// `BrewedPotionTrigger` (`BrewingStandMenu`): the potion taken out.
    BrewedPotion { potion: &'a str },
    /// `ConstructBeaconTrigger` (`BeaconBlockEntity`): the pyramid level.
    ConstructBeacon { levels: i32 },
    /// `UsedTotemTrigger` (`LivingEntity`): the totem as it was consumed.
    UsedTotem { stack: &'a ItemStack },
    /// `DistanceTrigger.trigger` (`nether_travel` / `fall_from_height`): the start position.
    Distance { kind: TriggerKind, start: [f64; 3] },
    /// `LevitationTrigger.trigger` (`ServerPlayer`): the effect's start and duration.
    Levitation { start: [f64; 3], duration: i32 },
    /// `PlayerTrigger` (`started_riding` / `slept_in_bed` / `voluntary_exile` / `hero_of_the_village`):
    /// no payload.
    PlayerOnly { kind: TriggerKind },
    /// `FishingRodHookedTrigger` (`FishingHook`): the rod, the hooked entity
    /// (or the hook itself), the hooked item entity's stack, and the looted items.
    FishingRodHooked {
        rod: &'a ItemStack,
        hooked: Option<&'a EntityInfo<'a>>,
        hooked_item: Option<&'a ItemStack>,
        items: &'a [ItemStack],
    },
    /// `KilledByArrowTrigger` (`AbstractArrow`): the victims, their distinct
    /// entity-type count, and the firing weapon.
    KilledByArrow {
        victims: &'a [EntityInfo<'a>],
        unique_entity_types: i32,
        fired_from_weapon: Option<&'a ItemStack>,
    },
    /// `LightningStrikeTrigger` (`LightningBolt`): the bolt and its bystanders.
    LightningStrike { lightning: &'a EntityInfo<'a>, bystanders: &'a [EntityInfo<'a>] },
    /// `ChanneledLightningTrigger` (`LightningBolt`): the struck entities.
    ChanneledLightning { victims: &'a [EntityInfo<'a>] },
    /// `SummonedEntityTrigger.trigger` (`summoned_entity`): the entity the player summoned.
    SummonedEntity { entity: &'a EntityInfo<'a> },
    /// `PickedUpItemTrigger.trigger` (`thrown_item_picked_up_by_entity` / `_player`): the stack
    /// picked up and the entity that picked it up.
    PickedUpItem { kind: TriggerKind, stack: &'a ItemStack, entity: Option<&'a EntityInfo<'a>> },
    /// `ItemDurabilityTrigger.trigger` (`item_durability_changed`): the item and its new damage
    /// value (unclamped, as `ItemStack.applyDamage` passes `getDamageValue() + amount`).
    ItemDurabilityChanged { stack: &'a ItemStack, new_durability: i32 },
    /// `UsingItemTrigger.trigger` (`using_item`): the stack being used, raised every tick.
    UsingItem { stack: &'a ItemStack },
    /// `PlayerInteractTrigger.trigger` (`player_interacted_with_entity`,
    /// `player_sheared_equipment`): the item used and the entity interacted with.
    PlayerInteracted { kind: TriggerKind, stack: &'a ItemStack, entity: &'a EntityInfo<'a> },
    /// `BeeNestDestroyedTrigger.trigger` (`bee_nest_destroyed`): the destroyed state, the tool and
    /// the occupant count before the release.
    BeeNestDestroyed { state: BlockState, stack: &'a ItemStack, bees_inside: i32 },
    /// `SlideDownBlockTrigger.trigger` (`slide_down_block`): the honey block's state.
    SlideDownBlock { state: BlockState },
    /// `FallAfterExplosionTrigger.trigger` (`fall_after_explosion`): the explosion impact position
    /// and the causing entity (`None` for a null source).
    FallAfterExplosion { start: [f64; 3], cause: Option<&'a EntityInfo<'a>> },
    /// `CuredZombieVillagerTrigger.trigger` (`cured_zombie_villager`): the cured zombie and the
    /// villager it became.
    CuredZombieVillager { zombie: &'a EntityInfo<'a>, villager: &'a EntityInfo<'a> },
    /// `DefaultBlockInteractionTrigger` / `AnyBlockInteractionTrigger` (`default_block_use` /
    /// `any_block_use`): the clicked block and the tool (`None` = `default_block_use`'s BLOCK_USE
    /// context, which carries no TOOL).
    BlockUse { kind: TriggerKind, origin: [i32; 3], state: BlockState, tool: Option<&'a ItemStack> },
}

impl Event<'_> {
    /// The listener kind this event is dispatched to.
    pub fn kind(&self) -> TriggerKind {
        match self {
            Event::Tick => TriggerKind::Tick,
            Event::Location => TriggerKind::Location,
            Event::InventoryChanged(_) => TriggerKind::InventoryChanged,
            Event::Killed { kind, .. } => *kind,
            Event::ChangedDimension { .. } => TriggerKind::ChangedDimension,
            Event::RecipeUnlocked { .. } => TriggerKind::RecipeUnlocked,
            Event::ConsumeItem { .. } => TriggerKind::ConsumeItem,
            Event::UsedOnLocation { kind, .. } => *kind,
            Event::FilledBucket { .. } => TriggerKind::FilledBucket,
            Event::GeneratedContainerLoot { .. } => TriggerKind::GeneratesContainerLoot,
            Event::UsedEnderEye { .. } => TriggerKind::UsedEnderEye,
            Event::ShotCrossbow { .. } => TriggerKind::ShotCrossbow,
            Event::SpearMobs { .. } => TriggerKind::SpearMobs,
            Event::TameAnimal { .. } => TriggerKind::TameAnimal,
            Event::VillagerTrade { .. } => TriggerKind::VillagerTrade,
            Event::EnterBlock { .. } => TriggerKind::EnterBlock,
            Event::RecipeCrafted { .. } => TriggerKind::RecipeCrafted,
            Event::CrafterRecipeCrafted { .. } => TriggerKind::CrafterRecipeCrafted,
            Event::BredAnimals { .. } => TriggerKind::BredAnimals,
            Event::EffectsChanged { .. } => TriggerKind::EffectsChanged,
            Event::HurtEntity { kind, .. } => *kind,
            Event::EnchantedItem { .. } => TriggerKind::EnchantedItem,
            Event::TargetHit { .. } => TriggerKind::TargetHit,
            Event::BrewedPotion { .. } => TriggerKind::BrewedPotion,
            Event::ConstructBeacon { .. } => TriggerKind::ConstructBeacon,
            Event::UsedTotem { .. } => TriggerKind::UsedTotem,
            Event::Distance { kind, .. } => *kind,
            Event::Levitation { .. } => TriggerKind::Levitation,
            Event::PlayerOnly { kind } => *kind,
            Event::FishingRodHooked { .. } => TriggerKind::FishingRodHooked,
            Event::KilledByArrow { .. } => TriggerKind::KilledByArrow,
            Event::LightningStrike { .. } => TriggerKind::LightningStrike,
            Event::ChanneledLightning { .. } => TriggerKind::ChanneledLightning,
            Event::SummonedEntity { .. } => TriggerKind::SummonedEntity,
            Event::PickedUpItem { kind, .. } => *kind,
            Event::ItemDurabilityChanged { .. } => TriggerKind::ItemDurabilityChanged,
            Event::UsingItem { .. } => TriggerKind::UsingItem,
            Event::PlayerInteracted { kind, .. } => *kind,
            Event::BeeNestDestroyed { .. } => TriggerKind::BeeNestDestroyed,
            Event::SlideDownBlock { .. } => TriggerKind::SlideDownBlock,
            Event::FallAfterExplosion { .. } => TriggerKind::FallAfterExplosion,
            Event::CuredZombieVillager { .. } => TriggerKind::CuredZombieVillager,
            Event::BlockUse { kind, .. } => *kind,
        }
    }
}

/// `SimpleCriterionTrigger.trigger`'s per-listener test: the trigger's own check, then the
/// `player` predicate against the subject player (`EntityPredicate.createContext(player, player)`).
/// `scope` reads the subject level (block states, biomes, structure pieces) and ORIGIN.
pub fn matches<R: LootRng>(
    cond: &Conditions,
    player: &EntityInfo<'_>,
    event: &Event<'_>,
    scope: &TriggerScope<'_>,
    rng: &mut R,
) -> bool {
    let player_ok = |p: &Option<Vec<LootCondition>>, rng: &mut R| match p {
        None => true,
        Some(conds) => conditions_match(conds, &ctx_for(player, scope), rng),
    };
    match (cond, event) {
        (Conditions::Player { player: p }, Event::Tick | Event::Location) => player_ok(p, rng),
        (Conditions::Killed { player: p, entity, killing_blow }, Event::Killed { other, damage, .. }) => {
            if let Some(kb) = killing_blow
                && !damage_source_matches(&ctx_for(player, scope), kb, damage, rng)
            {
                return false;
            }
            let entity_ok = match entity {
                None => true,
                Some(conds) => conditions_match(conds, &ctx_for(other, scope), rng),
            };
            entity_ok && player_ok(p, rng)
        }
        (Conditions::InventoryChanged { player: p, slots, items }, Event::InventoryChanged(inv)) => {
            if !slots.matches(inv.full, inv.stacks.len(), || inv.stacks.iter().filter(|s| s.is_some()).count()) {
                return false;
            }
            if !player_ok(p, rng) {
                return false;
            }
            let ctx = ctx_for(player, scope);
            match items.as_slice() {
                [] => true,
                [only] => inv.changed.is_some_and(|c| item_predicate_matches(&ctx, only, c, rng)),
                many => {
                    // Every predicate must be satisfied by some slot (`removeIf` over the slots).
                    let mut left: Vec<&ItemPredicate> = many.iter().collect();
                    for stack in inv.stacks.iter().flatten() {
                        left.retain(|p| !item_predicate_matches(&ctx, p, stack, rng));
                        if left.is_empty() {
                            return true;
                        }
                    }
                    left.is_empty()
                }
            }
        }
        (Conditions::RecipeUnlocked { player: p, recipes }, Event::RecipeUnlocked { recipe: r }) => {
            // `RecipeUnlockedTrigger.TriggerInstance.matches` (`RecipeUnlockedTrigger`):
            // `this.recipes.stream().anyMatch(holder -> holder.is(recipe.id()))`, then the player.
            holder_matches("minecraft:recipe", recipes, r) && player_ok(p, rng)
        }
        (Conditions::ChangedDimension { player: p, from, to }, Event::ChangedDimension { from: f, to: t }) => {
            from.as_deref().is_none_or(|x| x == *f) && to.as_deref().is_none_or(|x| x == *t) && player_ok(p, rng)
        }
        (Conditions::ConsumeItem { player: p, item }, Event::ConsumeItem { stack }) => {
            let ctx = ctx_for(player, scope);
            item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, stack, rng)) && player_ok(p, rng)
        }
        (Conditions::UsedOnLocation { player: p, location }, Event::UsedOnLocation { origin, state, tool, .. }) => {
            // `SimpleCriterionTrigger.trigger` checks `player` first, then
            // `ItemUsedOnLocationTrigger.TriggerInstance.matches` runs `location` over the
            // ADVANCEMENT_LOCATION context (`ItemUsedOnLocationTrigger`): ORIGIN is the
            // block's centre, BLOCK_STATE the state, TOOL the stack, THIS_ENTITY the player. A
            // `location_check` offset reads the cell at ORIGIN + offset through `block_at`.
            if !player_ok(p, rng) {
                return false;
            }
            let Some(conds) = location else { return true };
            let [x, y, z] = *origin;
            let at = |dx: i32, dy: i32, dz: i32| (scope.block_at)(x + dx, y + dy, z + dz);
            let ctx = LootContext {
                block_state: Some(*state),
                tool: Some(*tool),
                this_entity: Some(player),
                origin: Some([f64::from(x) + 0.5, f64::from(y) + 0.5, f64::from(z) + 0.5]),
                block_at: Some(&at),
                biome_at: Some(scope.biome_at),
                structures_at: Some(scope.structures_at),
                dimension: player.dimension,
                ..Default::default()
            };
            conditions_match(conds, &ctx, rng)
        }
        (Conditions::FilledBucket { player: p, item }, Event::FilledBucket { stack }) => {
            // `FilledBucketTrigger.matches`: `item` (when present) tests the bucket, then the player.
            let ctx = ctx_for(player, scope);
            item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, stack, rng)) && player_ok(p, rng)
        }
        (Conditions::LootTableUsed { player: p, loot_tables }, Event::GeneratedContainerLoot { table }) => {
            // `LootTableTrigger.TriggerInstance.matches` (`LootTableTrigger`):
            // the holder set contains the key, then the player predicate.
            holder_matches("minecraft:loot_table", loot_tables, table) && player_ok(p, rng)
        }
        (Conditions::UsedEnderEye { player: p, distance }, Event::UsedEnderEye { sqr_distance }) => {
            // `UsedEnderEyeTrigger.TriggerInstance.matches` (`UsedEnderEyeTrigger`):
            // `MinMaxBounds.Doubles.matchesSqr` compares the squared bounds against the squared
            // horizontal distance.
            let sqr = |b: &Bounds<f64>| Bounds { min: b.min.map(|m| m * m), max: b.max.map(|m| m * m) };
            distance.as_ref().is_none_or(|d| sqr(d).matches(*sqr_distance)) && player_ok(p, rng)
        }
        (Conditions::SpearMobs { player: p, count }, Event::SpearMobs { count: stabbed }) => {
            // `SpearMobsTrigger.TriggerInstance.matches` (`SpearMobsTrigger`):
            // `count` empty, or `requiredCount >= count`; then the player predicate.
            count.is_none_or(|c| *stabbed >= c) && player_ok(p, rng)
        }
        (Conditions::ShotCrossbow { player: p, item }, Event::ShotCrossbow { stack }) => {
            let ctx = ctx_for(player, scope);
            item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, stack, rng)) && player_ok(p, rng)
        }
        (Conditions::TameAnimal { player: p, entity }, Event::TameAnimal { entity: animal }) => {
            // `TameAnimalTrigger.TriggerInstance.matches`: `entity` (the tamed animal), then the player.
            entity.as_ref().is_none_or(|conds| conditions_match(conds, &ctx_for(animal, scope), rng)) && player_ok(p, rng)
        }
        (Conditions::VillagerTrade { player: p, villager, item }, Event::VillagerTrade { villager: v, result }) => {
            // `VillagerTrade.TriggerInstance.matches`: `villager` (the trader), `item` (the trade's result), then the player.
            let ctx = ctx_for(player, scope);
            villager.as_ref().is_none_or(|conds| conditions_match(conds, &ctx_for(v, scope), rng))
                && item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, result, rng))
                && player_ok(p, rng)
        }
        (Conditions::EnterBlock { player: p, block }, Event::EnterBlock { state }) => {
            // `EnterBlockTrigger.TriggerInstance.matches`: the `block` holder, then the `state`
            // properties (`EnterBlockTrigger`), then the player predicate.
            block.as_ref().is_none_or(|pred| block_predicate_matches(pred, *state)) && player_ok(p, rng)
        }
        (Conditions::RecipeCrafted { player: p, recipes, ingredients }, Event::RecipeCrafted { recipe: r, ingredients: used } | Event::CrafterRecipeCrafted { recipe: r, ingredients: used }) => {
            // `RecipeCraftedTrigger.TriggerInstance.matches`: the recipe holder set contains the
            // id, then each ingredient predicate must consume one distinct used stack
            // (`RecipeCraftedTrigger`).
            if !holder_matches("minecraft:recipe", recipes, r) {
                return false;
            }
            let ctx = ctx_for(player, scope);
            let mut remaining: Vec<&ItemStack> = used.iter().collect();
            for pred in ingredients {
                let Some(pos) = remaining.iter().position(|s| item_predicate_matches(&ctx, pred, s, rng)) else {
                    return false;
                };
                remaining.remove(pos);
            }
            player_ok(p, rng)
        }
        (Conditions::BredAnimals { player: p, parent, partner, child }, Event::BredAnimals { parent: pa, partner: pb, child: ch }) => {
            // `BredAnimalsTrigger.TriggerInstance.matches` (`BredAnimalsTrigger`): an
            // absent `child` matches a null offspring; the two parent predicates match in either
            // order (the caller's `parent` may be the criterion's `partner`).
            if let Some(conds) = child
                && !ch.is_some_and(|c| conditions_match(conds, &ctx_for(c, scope), rng))
            {
                return false;
            }
            let side = |pred: &Option<Vec<LootCondition>>, e: &EntityInfo<'_>, rng: &mut R| match pred {
                None => true,
                Some(conds) => conditions_match(conds, &ctx_for(e, scope), rng),
            };
            let ordered = side(parent, pa, rng) && side(partner, pb, rng);
            let swapped = side(parent, pb, rng) && side(partner, pa, rng);
            (ordered || swapped) && player_ok(p, rng)
        }
        (Conditions::EffectsChanged { player: p, effects, source }, Event::EffectsChanged { effects: active, source: src }) => {
            // `EffectsChangedTrigger.TriggerInstance.matches` (`EffectsChangedTrigger`):
            // the `effects` map over the player's active effects, then `source` (present only when
            // the change had a causing entity), then the player predicate.
            if !mob_effects_match(effects, &|name| active.iter().find(|(n, _)| n == name).map(|(_, e)| *e)) {
                return false;
            }
            let source_ok = match source {
                None => true,
                Some(conds) => src.is_some_and(|s| conditions_match(conds, &ctx_for(s, scope), rng)),
            };
            source_ok && player_ok(p, rng)
        }
        (
            Conditions::HurtEntity { player: p, damage, entity },
            Event::HurtEntity { victim, source, original, actual, blocked, .. },
        ) => {
            // `PlayerHurtEntityTrigger.TriggerInstance.matches` /
            // `EntityHurtPlayerTrigger.TriggerInstance.matches`: `damage` first,
            // then the victim predicate (`player_hurt_entity` only), then the player.
            if let Some(d) = damage
                && !damage_predicate_matches(
                    &ctx_for(player, scope),
                    d,
                    source,
                    *original,
                    *actual,
                    *blocked,
                    rng,
                )
            {
                return false;
            }
            if let Some(conds) = entity {
                let Some(v) = victim else { return false };
                if !conditions_match(conds, &ctx_for(v, scope), rng) {
                    return false;
                }
            }
            player_ok(p, rng)
        }
        (Conditions::EnchantedItem { player: p, item, levels }, Event::EnchantedItem { stack, levels: l }) => {
            // `EnchantedItemTrigger.TriggerInstance.matches`: `item`, then `levels`.
            let ctx = ctx_for(player, scope);
            item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, stack, rng))
                && levels.matches(*l)
                && player_ok(p, rng)
        }
        (
            Conditions::TargetHit { player: p, signal_strength, projectile },
            Event::TargetHit { projectile: hit, signal_strength: strength },
        ) => {
            // `TargetBlockTrigger.TriggerInstance.matches`
            // (`TargetBlockTrigger`): the signal bounds, then the
            // optional projectile predicate over the projectile's loot
            // context.
            if !signal_strength.matches(*strength) {
                return false;
            }
            // `!this.projectile.isPresent() || this.projectile.get().matches(
            // projectileContext)` — the projectile's own context
            // (`EntityPredicate.createContext(player, projectile)`).
            let projectile_ctx = ctx_for(hit, scope);
            projectile
                .as_ref()
                .is_none_or(|preds| conditions_match(preds, &projectile_ctx, rng))
                && player_ok(p, rng)
        }
        (Conditions::BrewedPotion { player: p, potions, effects }, Event::BrewedPotion { potion: brewed }) => {
            // `BrewedPotionTrigger.TriggerInstance.matches` with `PotionsPredicate.matches`.
            potions.as_ref().is_none_or(|set| holder_matches("minecraft:potion", set, brewed))
                && effects.as_ref().is_none_or(|preds| potion_effects_match(preds, brewed))
                && player_ok(p, rng)
        }
        (Conditions::ConstructBeacon { player: p, level }, Event::ConstructBeacon { levels }) => {
            // `ConstructBeaconTrigger.TriggerInstance.matches`: the pyramid level.
            level.matches(*levels) && player_ok(p, rng)
        }
        (Conditions::UsedTotem { player: p, item }, Event::UsedTotem { stack }) => {
            // `UsedTotemTrigger.TriggerInstance.matches`: `item.isEmpty() || item.test(...)`.
            let ctx = ctx_for(player, scope);
            item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, stack, rng)) && player_ok(p, rng)
        }
        (Conditions::Distance { player: p, start_position, distance }, Event::Distance { start, .. }) => {
            // `DistanceTrigger.TriggerInstance.matches` (`DistanceTrigger`):
            // `start_position` over the entered position (the CURRENT level's
            // block lookup, as vanilla passes `player.level()`), then `distance`
            // between the entered and the player's position.
            let Some(pos) = player.pos else { return false };
            if let Some(sp) = start_position {
                let at = EntityInfo { pos: Some(*start), dimension: player.dimension, ..Default::default() };
                if !location_predicate_matches(&ctx_for(player, scope), sp, &at, rng) {
                    return false;
                }
            }
            if let Some(d) = distance
                && !d.matches(start[0], start[1], start[2], pos[0], pos[1], pos[2])
            {
                return false;
            }
            player_ok(p, rng)
        }
        (Conditions::Levitation { player: p, distance, duration }, Event::Levitation { start, duration: d }) => {
            // `LevitationTrigger.TriggerInstance.matches` (`LevitationTrigger`).
            let Some(pos) = player.pos else { return false };
            if let Some(dist) = distance
                && !dist.matches(start[0], start[1], start[2], pos[0], pos[1], pos[2])
            {
                return false;
            }
            duration.matches(*d) && player_ok(p, rng)
        }
        (Conditions::PlayerOnly { player: p }, Event::PlayerOnly { .. }) => player_ok(p, rng),
        (
            Conditions::FishingRodHooked { player: p, rod, entity, item },
            Event::FishingRodHooked { rod: used_rod, hooked, hooked_item, items },
        ) => {
            // `FishingRodHookedTrigger.TriggerInstance.matches` (`FishingRodHookedTrigger`):
            // `rod`, then `entity` against the hooked entity (or the hook itself),
            // then `item` against the hooked item entity's stack or any looted item.
            let ctx = ctx_for(player, scope);
            if let Some(rod_pred) = rod
                && !item_predicate_matches(&ctx, rod_pred, used_rod, rng)
            {
                return false;
            }
            if let Some(conds) = entity {
                let Some(h) = hooked else { return false };
                if !conditions_match(conds, &ctx_for(h, scope), rng) {
                    return false;
                }
            }
            if let Some(item_pred) = item {
                let hooked_ok = hooked_item.is_some_and(|s| item_predicate_matches(&ctx, item_pred, s, rng));
                let loot_ok = items.iter().any(|s| item_predicate_matches(&ctx, item_pred, s, rng));
                if !hooked_ok && !loot_ok {
                    return false;
                }
            }
            player_ok(p, rng)
        }
        (
            Conditions::KilledByArrow { player: p, victims, unique_entity_types, fired_from_weapon },
            Event::KilledByArrow { victims: struck, unique_entity_types: unique, fired_from_weapon: weapon },
        ) => {
            // `KilledByArrowTrigger.TriggerInstance.matches` (`KilledByArrowTrigger`):
            // the weapon (a null weapon only passes an empty predicate), then each
            // victim predicate against a distinct struck entity, then the count of
            // distinct entity types.
            let weapon_ok = match fired_from_weapon {
                None => true,
                Some(pred) => weapon.is_some_and(|w| item_predicate_matches(&ctx_for(player, scope), pred, w, rng)),
            };
            if !weapon_ok {
                return false;
            }
            let mut left: Vec<&EntityInfo<'_>> = struck.iter().collect();
            for conds in victims {
                let Some(pos) = left
                    .iter()
                    .position(|e| conditions_match(conds, &ctx_for(e, scope), rng))
                else {
                    return false;
                };
                left.remove(pos);
            }
            unique_entity_types.matches(*unique) && player_ok(p, rng)
        }
        (
            Conditions::LightningStrike { player: p, lightning, bystander },
            Event::LightningStrike { lightning: bolt, bystanders },
        ) => {
            // `LightningStrikeTrigger.TriggerInstance.matches` (`LightningStrikeTrigger`):
            // the bolt predicate, then at least one bystander matches.
            if let Some(conds) = lightning
                && !conditions_match(conds, &ctx_for(bolt, scope), rng)
            {
                return false;
            }
            if let Some(conds) = bystander
                && !bystanders.iter().any(|b| conditions_match(conds, &ctx_for(b, scope), rng))
            {
                return false;
            }
            player_ok(p, rng)
        }
        (Conditions::ChanneledLightning { player: p, victims }, Event::ChanneledLightning { victims: struck }) => {
            // `ChanneledLightningTrigger.TriggerInstance.matches` (`ChanneledLightningTrigger`):
            // each predicate must match some struck entity.
            for conds in victims {
                if !struck.iter().any(|v| conditions_match(conds, &ctx_for(v, scope), rng)) {
                    return false;
                }
            }
            player_ok(p, rng)
        }
        (Conditions::SummonedEntity { player: p, entity }, Event::SummonedEntity { entity: summoned }) => {
            // `SummonedEntityTrigger.TriggerInstance.matches`: `entity`, then the player.
            entity
                .as_ref()
                .is_none_or(|conds| conditions_match(conds, &ctx_for(summoned, scope), rng))
                && player_ok(p, rng)
        }
        (
            Conditions::PickedUpItem { player: p, item, entity },
            Event::PickedUpItem { stack, entity: picker, .. },
        ) => {
            // `PickedUpItemTrigger.TriggerInstance.matches` (`PickedUpItemTrigger`):
            // `item` over the picked stack, then `entity` over the picker context.
            let ctx = ctx_for(player, scope);
            if let Some(ip) = item
                && !item_predicate_matches(&ctx, ip, stack, rng)
            {
                return false;
            }
            match entity {
                None => {}
                Some(conds) => {
                    let Some(e) = picker else { return false };
                    if !conditions_match(conds, &ctx_for(e, scope), rng) {
                        return false;
                    }
                }
            }
            player_ok(p, rng)
        }
        (
            Conditions::ItemDurabilityChanged { player: p, item, durability, delta },
            Event::ItemDurabilityChanged { stack, new_durability },
        ) => {
            // `ItemDurabilityTrigger.TriggerInstance.matches` (`ItemDurabilityTrigger`):
            // `item`, then `durability = getMaxDamage() - newDurability` and
            // `delta = getDamageValue() - newDurability`.
            let ctx = ctx_for(player, scope);
            if let Some(ip) = item
                && !item_predicate_matches(&ctx, ip, stack, rng)
            {
                return false;
            }
            let max_damage = mc_loot::stack_max_damage(stack).unwrap_or(0);
            if !durability.matches(max_damage - new_durability) {
                return false;
            }
            delta.matches(mc_loot::stack_damage_value(stack) - new_durability) && player_ok(p, rng)
        }
        (Conditions::UsingItem { player: p, item }, Event::UsingItem { stack }) => {
            // `UsingItemTrigger.TriggerInstance.matches`: the optional `item`.
            let ctx = ctx_for(player, scope);
            item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, stack, rng)) && player_ok(p, rng)
        }
        (
            Conditions::PlayerInteracted { player: p, item, entity },
            Event::PlayerInteracted { stack, entity: target, .. },
        ) => {
            // `PlayerInteractTrigger.TriggerInstance.matches` (`PlayerInteractTrigger`):
            // `item` over the awarded stack, then `entity` over the target's context.
            let ctx = ctx_for(player, scope);
            if let Some(ip) = item
                && !item_predicate_matches(&ctx, ip, stack, rng)
            {
                return false;
            }
            entity
                .as_ref()
                .is_none_or(|conds| conditions_match(conds, &ctx_for(target, scope), rng))
                && player_ok(p, rng)
        }
        (
            Conditions::BeeNestDestroyed { player: p, block, item, bees_inside },
            Event::BeeNestDestroyed { state, stack, bees_inside: inside },
        ) => {
            // `BeeNestDestroyedTrigger.TriggerInstance.matches` (`BeeNestDestroyedTrigger`):
            // the block holder and `state`, the tool, then `num_bees_inside`.
            if block.as_ref().is_some_and(|pred| !block_predicate_matches(pred, *state)) {
                return false;
            }
            let ctx = ctx_for(player, scope);
            item.as_ref().is_none_or(|ip| item_predicate_matches(&ctx, ip, stack, rng))
                && bees_inside.matches(*inside)
                && player_ok(p, rng)
        }
        (Conditions::SlideDownBlock { player: p, block }, Event::SlideDownBlock { state }) => {
            // `SlideDownBlockTrigger.TriggerInstance.matches` (`SlideDownBlockTrigger`).
            block.as_ref().is_none_or(|pred| block_predicate_matches(pred, *state)) && player_ok(p, rng)
        }
        (
            Conditions::FallAfterExplosion { player: p, start_position, distance, cause },
            Event::FallAfterExplosion { start, cause: cause_entity },
        ) => {
            // `FallAfterExplosionTrigger.TriggerInstance.matches` (`FallAfterExplosionTrigger`):
            // `start_position` over the entered position, `distance` entered → current, then `cause`.
            let Some(pos) = player.pos else { return false };
            if let Some(sp) = start_position {
                let at = EntityInfo { pos: Some(*start), dimension: player.dimension, ..Default::default() };
                if !location_predicate_matches(&ctx_for(player, scope), sp, &at, rng) {
                    return false;
                }
            }
            if let Some(d) = distance
                && !d.matches(start[0], start[1], start[2], pos[0], pos[1], pos[2])
            {
                return false;
            }
            if let Some(conds) = cause {
                let Some(c) = cause_entity else { return false };
                if !conditions_match(conds, &ctx_for(c, scope), rng) {
                    return false;
                }
            }
            player_ok(p, rng)
        }
        (
            Conditions::CuredZombieVillager { player: p, zombie, villager },
            Event::CuredZombieVillager { zombie: z, villager: v },
        ) => {
            // `CuredZombieVillagerTrigger.TriggerInstance.matches` (`CuredZombieVillagerTrigger`).
            zombie
                .as_ref()
                .is_none_or(|conds| conditions_match(conds, &ctx_for(z, scope), rng))
                && villager
                    .as_ref()
                    .is_none_or(|conds| conditions_match(conds, &ctx_for(v, scope), rng))
                && player_ok(p, rng)
        }
        (
            Conditions::BlockUse { player: p, location },
            Event::BlockUse { origin, state, tool, .. },
        ) => {
            // `DefaultBlockInteractionTrigger.matches` / `AnyBlockInteractionTrigger.matches`:
            // the `location` predicate over the clicked block's context — ADVANCEMENT_LOCATION for
            // `any_block_use` (TOOL = the held stack) and BLOCK_USE for `default_block_use` (no
            // TOOL), /.
            if !player_ok(p, rng) {
                return false;
            }
            let Some(conds) = location else { return true };
            let [x, y, z] = *origin;
            let at = |dx: i32, dy: i32, dz: i32| (scope.block_at)(x + dx, y + dy, z + dz);
            let ctx = LootContext {
                block_state: Some(*state),
                tool: *tool,
                this_entity: Some(player),
                origin: Some([f64::from(x) + 0.5, f64::from(y) + 0.5, f64::from(z) + 0.5]),
                block_at: Some(&at),
                biome_at: Some(scope.biome_at),
                structures_at: Some(scope.structures_at),
                dimension: player.dimension,
                ..Default::default()
            };
            conditions_match(conds, &ctx, rng)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn inventory_slot_bounds_only_count_when_needed() {
        let any = Bounds::any();
        let mut slots = SlotBounds { occupied: any, full: any, empty: any };
        let unused = || panic!("an unobserved occupied count must not scan the inventory");
        assert!(slots.matches(1, 41, unused));

        slots.full.min = Some(2);
        slots.occupied.max = Some(2);
        assert!(!slots.matches(1, 41, unused));
        assert!(slots.matches(2, 41, || 2));
        assert!(!slots.matches(2, 41, || 3));

        slots.occupied = any;
        slots.empty.min = Some(39);
        assert!(slots.matches(2, 41, || 2));
        assert!(!slots.matches(2, 41, || 3));
    }

    /// `enter_block` reads the 26.3 `blocks` key (`EnterBlockTrigger`) and not the
    /// 26.2 `block` key, which the 26.3 codec ignores, so it cannot narrow the trigger.
    #[test]
    fn enter_block_reads_blocks_not_the_26_2_block_key() {
        let scoped = TriggerInstance::parse("minecraft:enter_block", Some(&json!({"blocks": "minecraft:water"})))
            .expect("enter_block with blocks parses");
        let Conditions::EnterBlock { block, .. } = scoped.conditions else { panic!("enter_block") };
        assert!(block.is_some_and(|p| p.blocks.is_some()));

        let legacy = TriggerInstance::parse("minecraft:enter_block", Some(&json!({"block": "minecraft:water"})))
            .expect("enter_block with the 26.2 key parses");
        let Conditions::EnterBlock { block, .. } = legacy.conditions else { panic!("enter_block") };
        assert!(block.is_none());
    }

    /// `slide_down_block` reads `blocks` (`SlideDownBlockTrigger`).
    #[test]
    fn slide_down_block_reads_blocks() {
        let inst = TriggerInstance::parse("minecraft:slide_down_block", Some(&json!({"blocks": "minecraft:honey_block"})))
            .expect("slide_down_block with blocks parses");
        let Conditions::SlideDownBlock { block, .. } = inst.conditions else { panic!("slide_down_block") };
        assert!(block.is_some_and(|p| p.blocks.is_some()));
    }

    /// `bee_nest_destroyed` reads `blocks` (`BeeNestDestroyedTrigger`) and keeps `item`.
    #[test]
    fn bee_nest_destroyed_reads_blocks() {
        let inst = TriggerInstance::parse("minecraft:bee_nest_destroyed", Some(&json!({"blocks": "minecraft:bee_nest"})))
            .expect("bee_nest_destroyed with blocks parses");
        let Conditions::BeeNestDestroyed { block, .. } = inst.conditions else { panic!("bee_nest_destroyed") };
        assert!(block.is_some_and(|p| p.blocks.is_some()));
    }

    struct NoRng;
    impl mc_loot::LootRng for NoRng {
        fn next_f32(&mut self) -> f32 {
            0.5
        }
        fn next_i32(&mut self, _bound: i32) -> i32 {
            0
        }
        fn next_bool(&mut self) -> bool {
            false
        }
    }

    fn noop_block(_: i32, _: i32, _: i32) -> Option<BlockState> {
        None
    }
    fn noop_biome(_: i32, _: i32, _: i32) -> Option<u16> {
        None
    }
    fn noop_structs(_: i32, _: i32, _: i32, _: &dyn Fn(&str) -> bool) -> bool {
        false
    }
    static BLOCK_AT: fn(i32, i32, i32) -> Option<BlockState> = noop_block;
    static BIOME_AT: fn(i32, i32, i32) -> Option<u16> = noop_biome;
    static STRUCTS_AT: fn(i32, i32, i32, &dyn Fn(&str) -> bool) -> bool = noop_structs;

    fn scope() -> TriggerScope<'static> {
        TriggerScope { origin: [0.0, 0.0, 0.0], block_at: &BLOCK_AT, biome_at: &BIOME_AT, structures_at: &STRUCTS_AT }
    }

    /// 26.3 `UsedEnderEyeTrigger.TriggerInstance` is `(player, MinMaxBounds.Doubles distance)`
    /// (`UsedEnderEyeTrigger`): the trigger matches the squared horizontal distance
    /// to the located feature. 26.2's `item` predicate is gone.
    #[test]
    fn used_ender_eye_parses_distance_and_matches_sqr() {
        let inst = TriggerInstance::parse("minecraft:used_ender_eye", Some(&json!({"distance": {"min": 4}})))
            .expect("used_ender_eye with distance parses");
        let Conditions::UsedEnderEye { distance: Some(d), .. } = &inst.conditions else { panic!("used_ender_eye") };
        assert_eq!(d.min, Some(4.0));
        let player = EntityInfo::default();
        let scope = scope();
        let mut rng = NoRng;
        // `MinMaxBounds.Doubles.matchesSqr` (`MinMaxBounds`): min² ≤ v ≤ max².
        assert!(matches(&inst.conditions, &player, &Event::UsedEnderEye { sqr_distance: 25.0 }, &scope, &mut rng));
        assert!(!matches(&inst.conditions, &player, &Event::UsedEnderEye { sqr_distance: 9.0 }, &scope, &mut rng));

        let legacy = TriggerInstance::parse(
            "minecraft:used_ender_eye",
            Some(&json!({"item": {"items": "minecraft:ender_eye"}})),
        )
        .expect("parse wrapper");
        assert!(matches!(legacy.conditions, Conditions::Unmodelled));
    }

    /// 26.3 `BrewedPotionTrigger.TriggerInstance.potion` is a `PotionsPredicate`
    /// with optional `potions` holder set (incl. `#tag`) and optional `effects` list.
    #[test]
    fn brewed_potion_parses_the_26_3_potions_object() {
        let inst = TriggerInstance::parse(
            "minecraft:brewed_potion",
            Some(&json!({"potion": {"potions": "minecraft:swiftness"}})),
        )
        .expect("brewed_potion with a potions set parses");
        let Conditions::BrewedPotion { potions: Some(set), effects: None, .. } = &inst.conditions else {
            panic!("brewed_potion")
        };
        assert_eq!(set, &vec!["minecraft:swiftness".to_string()]);
        let player = EntityInfo::default();
        let scope = scope();
        let mut rng = NoRng;
        assert!(matches(&inst.conditions, &player, &Event::BrewedPotion { potion: "minecraft:swiftness" }, &scope, &mut rng));
        assert!(!matches(&inst.conditions, &player, &Event::BrewedPotion { potion: "minecraft:awkward" }, &scope, &mut rng));

        let empty_effects = TriggerInstance::parse("minecraft:brewed_potion", Some(&json!({"potion": {"effects": []}})))
            .expect("empty effects parses");
        assert!(matches(&empty_effects.conditions, &player, &Event::BrewedPotion { potion: "minecraft:awkward" }, &scope, &mut rng));

        let speed_effect = TriggerInstance::parse(
            "minecraft:brewed_potion",
            Some(&json!({"potion": {"effects": [{"id": "minecraft:speed", "duration": {"min": 100}}]}})),
        )
        .expect("speed effect parses");
        assert!(matches(&speed_effect.conditions, &player, &Event::BrewedPotion { potion: "minecraft:swiftness" }, &scope, &mut rng));
        assert!(!matches(&speed_effect.conditions, &player, &Event::BrewedPotion { potion: "minecraft:awkward" }, &scope, &mut rng));
    }

    /// 26.3 `RecipeUnlockedTrigger.TriggerInstance.recipes` is a holder set
    /// (`RecipeUnlockedTrigger`, `Recipe.LIST_CODEC`): a bare id, array, or `#tag`.
    #[test]
    fn recipe_unlocked_accepts_a_holder_set() {
        let inst = TriggerInstance::parse(
            "minecraft:recipe_unlocked",
            Some(&json!({"recipes": ["minecraft:a", "minecraft:b"]})),
        )
        .expect("recipe_unlocked with a list parses");
        let Conditions::RecipeUnlocked { recipes, .. } = &inst.conditions else { panic!("recipe_unlocked") };
        assert_eq!(recipes, &vec!["minecraft:a".to_string(), "minecraft:b".to_string()]);
        let player = EntityInfo::default();
        let scope = scope();
        let mut rng = NoRng;
        assert!(matches(&inst.conditions, &player, &Event::RecipeUnlocked { recipe: "minecraft:b" }, &scope, &mut rng));
        assert!(!matches(&inst.conditions, &player, &Event::RecipeUnlocked { recipe: "minecraft:c" }, &scope, &mut rng));

        let tag = TriggerInstance::parse("minecraft:recipe_unlocked", Some(&json!({"recipes": "#minecraft:smithing"})))
            .expect("parse tag");
        let mut tag_map = TriggerTagMap::default();
        let mut reg_map = FxHashMap::default();
        let mut members = FxHashSet::default();
        members.insert("minecraft:netherite_sword_smithing".to_string());
        reg_map.insert("minecraft:smithing".to_string(), members);
        tag_map.insert("minecraft:recipe".to_string(), reg_map);
        set_trigger_tags(Some(tag_map));
        assert!(matches(&tag.conditions, &player, &Event::RecipeUnlocked { recipe: "minecraft:netherite_sword_smithing" }, &scope, &mut rng));
        assert!(!matches(&tag.conditions, &player, &Event::RecipeUnlocked { recipe: "minecraft:stick" }, &scope, &mut rng));
        set_trigger_tags(None);
    }

    /// 26.3 `LootTableTrigger.TriggerInstance.loot_tables` is a holder set
    /// (`LootTableTrigger`, `LootTable.LIST_CODEC`).
    #[test]
    fn loot_table_trigger_accepts_a_list() {
        let inst = TriggerInstance::parse(
            "minecraft:player_generates_container_loot",
            Some(&json!({"loot_tables": ["minecraft:chests/a", "minecraft:chests/b"]})),
        )
        .expect("loot_tables list parses");
        let Conditions::LootTableUsed { loot_tables, .. } = &inst.conditions else { panic!("loot_tables") };
        assert_eq!(loot_tables, &vec!["minecraft:chests/a".to_string(), "minecraft:chests/b".to_string()]);
        let player = EntityInfo::default();
        let scope = scope();
        let mut rng = NoRng;
        assert!(matches(&inst.conditions, &player, &Event::GeneratedContainerLoot { table: "minecraft:chests/b" }, &scope, &mut rng));
    }
}
